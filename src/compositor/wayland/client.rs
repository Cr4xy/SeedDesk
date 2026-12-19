use super::*;

pub(super) type WaylandClientRegistry = Mutex<HashMap<RawFd, Weak<WaylandClientBackpressure>>>;

const WAYLAND_SOCKET_SEND_BUFFER_REQUEST_BYTES: libc::c_int = 1024 * 1024;
const WAYLAND_BACKPRESSURE_SAMPLE_MASK: usize = 31;
pub(super) const WAYLAND_BACKPRESSURE_WARNING_BYTES: libc::c_int = 32 * 1024;
const WAYLAND_POINTER_HIGH_WATER_MAX_BYTES: libc::c_int = 64 * 1024;
const WAYLAND_PROTOCOL_NAME_MAX_CHARS: usize = 64;

pub(super) fn wayland_socket_queue(fd: RawFd) -> io::Result<WaylandSocketQueue> {
    let mut queued_bytes: libc::c_int = 0;
    if unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &raw mut queued_bytes) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut send_buffer_bytes: libc::c_int = 0;
    let mut length =
        libc::socklen_t::try_from(std::mem::size_of_val(&send_buffer_bytes)).unwrap_or_default();
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw mut send_buffer_bytes).cast(),
            &raw mut length,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(WaylandSocketQueue {
        queued_bytes,
        send_buffer_bytes,
    })
}

pub(super) fn set_wayland_socket_send_buffer(
    fd: RawFd,
    requested_bytes: libc::c_int,
) -> io::Result<libc::c_int> {
    if unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const requested_bytes).cast(),
            libc::socklen_t::try_from(std::mem::size_of_val(&requested_bytes)).unwrap_or_default(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(wayland_socket_queue(fd)?.send_buffer_bytes)
}

pub(super) fn configure_wayland_socket_send_buffer(fd: RawFd) -> io::Result<libc::c_int> {
    set_wayland_socket_send_buffer(fd, WAYLAND_SOCKET_SEND_BUFFER_REQUEST_BYTES)
}

pub(super) fn pointer_backpressure_watermarks(
    send_buffer_bytes: libc::c_int,
) -> (libc::c_int, libc::c_int) {
    // Reserve 3/4 of SO_SNDBUF for non-replaceable events (focus, keys, configures) and cap motion
    // so larger buffers don't delay coalescing.
    let high = (send_buffer_bytes / 4).clamp(1, WAYLAND_POINTER_HIGH_WATER_MAX_BYTES);
    (high, high / 2)
}

fn bounded_protocol_name(name: *const libc::c_char) -> String {
    if name.is_null() {
        return "unknown".to_owned();
    }
    // Protocol interface and message names come from libwayland's static
    // metadata, not from a client. Still bound the copied diagnostic so a
    // damaged descriptor cannot turn one record into unbounded output.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .chars()
        .take(WAYLAND_PROTOCOL_NAME_MAX_CHARS)
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WaylandSocketQueue {
    pub(super) queued_bytes: libc::c_int,
    pub(super) send_buffer_bytes: libc::c_int,
}

#[derive(Debug)]
pub(super) struct WaylandBackpressureEpisode {
    started: Instant,
    high_water_bytes: libc::c_int,
    low_water_bytes: libc::c_int,
    peak_queued_bytes: libc::c_int,
    send_buffer_bytes: libc::c_int,
    pub(super) sampled_events: u64,
    pub(super) coalesced_motions: u64,
    pub(super) forced_catchups: u64,
    latest_interface: String,
    latest_message: String,
    last_warning: Option<Instant>,
    motion_coalescing: bool,
}

#[derive(Debug, Default)]
pub(super) struct WaylandClientOutboundState {
    pub(super) observed_pressure: Option<WaylandBackpressureEpisode>,
    queue_observation_failure_reported: bool,
}

/// A process handle obtained from the socket's immutable peer credential.
/// A numeric PID opened afterwards cannot establish this binding.
#[derive(Debug)]
pub(super) struct SocketPeerProcess {
    descriptor: OwnedFd,
    identity: ObservedProcess,
}

impl SocketPeerProcess {
    pub(super) fn capture(stream: &UnixStream) -> Option<Arc<Self>> {
        let pid = unix_peer_pid(stream).ok()?;
        let descriptor = crate::unix_socket::peer_pidfd(stream).ok()?;
        if !Self::handle_is_live(&descriptor) {
            return None;
        }
        let (state, start_ticks) = process_state_and_start_ticks(pid).ok()?;
        if matches!(state, 'Z' | 'X' | 'x') || !Self::handle_is_live(&descriptor) {
            return None;
        }
        Some(Arc::new(Self {
            descriptor,
            identity: ObservedProcess { pid, start_ticks },
        }))
    }

    fn handle_is_live(descriptor: &OwnedFd) -> bool {
        let mut event = libc::pollfd {
            fd: descriptor.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Readability means exit. Errors, invalid handles and hangup also
        // refuse identity; only a successful empty poll establishes liveness.
        unsafe { libc::poll(&raw mut event, 1, 0) == 0 }
    }

    pub(super) fn observe(&self) -> Option<ObservedProcess> {
        if !Self::handle_is_live(&self.descriptor) {
            return None;
        }
        let (state, start_ticks) = process_state_and_start_ticks(self.identity.pid).ok()?;
        (start_ticks == self.identity.start_ticks
            && !matches!(state, 'Z' | 'X' | 'x')
            && Self::handle_is_live(&self.descriptor))
        .then_some(self.identity.clone())
    }

    pub(super) fn inspect_while_live<T>(
        &self,
        inspect: impl FnOnce(ObservedProcess) -> T,
    ) -> Option<T> {
        let identity = self.observe()?;
        let result = inspect(identity.clone());
        (self.observe()? == identity).then_some(result)
    }

    /// This handle was captured from the socket itself. Never reopen a PID,
    /// and refuse the broker (including in-process diagnostic clients).
    pub(super) fn can_terminate(&self) -> bool {
        self.identity.pid > 1 && self.identity.pid != std::process::id() && self.observe().is_some()
    }

    pub(super) fn force_quit(&self) -> io::Result<()> {
        if !self.can_terminate() {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
        // SAFETY: the descriptor pins this original socket peer; SIGKILL has
        // no userspace payload. No process-group or numeric-PID fallback.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.descriptor.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Per-client outbound socket backpressure state, kept independent of Rust ClientData so accepted
/// clients, Xwayland servers, drag bridges, and socketpair clients all receive tracking via
/// WaylandDisplayObserver.
#[derive(Debug)]
pub(super) struct WaylandClientBackpressure {
    socket_fd: RawFd,
    peer_pid: std::sync::atomic::AtomicI64,
    closed: AtomicBool,
    pub(super) outbound: Mutex<WaylandClientOutboundState>,
}

impl WaylandClientBackpressure {
    fn new(socket_fd: RawFd, peer_pid: Option<u32>) -> Self {
        Self {
            socket_fd,
            peer_pid: std::sync::atomic::AtomicI64::new(peer_pid.map_or(-1, i64::from)),
            closed: AtomicBool::new(false),
            outbound: Mutex::new(WaylandClientOutboundState::default()),
        }
    }

    pub(super) fn set_peer_pid(&self, pid: u32) {
        self.peer_pid.store(i64::from(pid), Ordering::Release);
    }

    fn peer_pid(&self) -> i64 {
        self.peer_pid.load(Ordering::Acquire)
    }

    fn queue_sample(&self) -> io::Result<WaylandSocketQueue> {
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::other("Wayland client socket is closed"));
        }
        wayland_socket_queue(self.socket_fd)
    }

    fn report_queue_observation_failure(&self, error: &io::Error) {
        let mut outbound = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::mem::replace(&mut outbound.queue_observation_failure_reported, true) {
            return;
        }
        warn!(
            event = "wayland_client_queue_observation_failed",
            pid = self.peer_pid(),
            %error,
            "replaceable pointer motion cannot inspect this client's outbound queue"
        );
    }

    fn note_protocol_queue(&self, sample: WaylandSocketQueue, interface: String, message: String) {
        // How long an episode lasted is only ever reported.
        let now = crate::clock::measurement();
        let (high_water_bytes, low_water_bytes) =
            pointer_backpressure_watermarks(sample.send_buffer_bytes);
        let mut outbound = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if outbound
            .observed_pressure
            .as_ref()
            .is_some_and(|episode| sample.queued_bytes <= episode.low_water_bytes)
        {
            let episode = outbound.observed_pressure.take().unwrap();
            let catchup_motion = episode.motion_coalescing;
            drop(outbound);
            self.log_backpressure_relieved(episode, sample.queued_bytes, catchup_motion);
            return;
        }
        if sample.queued_bytes < WAYLAND_BACKPRESSURE_WARNING_BYTES {
            return;
        }
        let episode =
            outbound
                .observed_pressure
                .get_or_insert_with(|| WaylandBackpressureEpisode {
                    started: now,
                    high_water_bytes,
                    low_water_bytes,
                    peak_queued_bytes: sample.queued_bytes,
                    send_buffer_bytes: sample.send_buffer_bytes,
                    sampled_events: 0,
                    coalesced_motions: 0,
                    forced_catchups: 0,
                    latest_interface: interface.clone(),
                    latest_message: message.clone(),
                    last_warning: None,
                    motion_coalescing: false,
                });
        episode.peak_queued_bytes = episode.peak_queued_bytes.max(sample.queued_bytes);
        episode.send_buffer_bytes = sample.send_buffer_bytes;
        episode.sampled_events = episode.sampled_events.saturating_add(1);
        episode.latest_interface = interface;
        episode.latest_message = message;
        let warn_now = episode
            .last_warning
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1));
        if warn_now {
            episode.last_warning = Some(now);
            warn!(
                event = "wayland_client_backpressure",
                pid = self.peer_pid(),
                queued_bytes = sample.queued_bytes,
                send_buffer_bytes = sample.send_buffer_bytes,
                high_water_bytes = episode.high_water_bytes,
                low_water_bytes = episode.low_water_bytes,
                duration_ms = crate::clock::measured_since(episode.started).as_millis(),
                sampled_events = episode.sampled_events,
                coalesced_motions = episode.coalesced_motions,
                interface = %episode.latest_interface,
                message = %episode.latest_message,
                "a Wayland client is falling behind server events"
            );
        }
    }

    /// Whether this replaceable pointer motion should occupy the client's one
    /// retained catch-up slot instead of libwayland's fixed outbound ring.
    pub(super) fn retain_pointer_motion(&self) -> bool {
        let sample = match self.queue_sample() {
            Ok(sample) => sample,
            Err(error) => {
                self.report_queue_observation_failure(&error);
                return false;
            }
        };
        // How long an episode lasted is only ever reported.
        let now = crate::clock::measurement();
        let (high_water_bytes, low_water_bytes) =
            pointer_backpressure_watermarks(sample.send_buffer_bytes);
        let mut outbound = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if outbound.observed_pressure.as_ref().is_some_and(|episode| {
            episode.motion_coalescing && sample.queued_bytes <= episode.low_water_bytes
        }) {
            let episode = outbound.observed_pressure.take().unwrap();
            drop(outbound);
            self.log_backpressure_relieved(episode, sample.queued_bytes, true);
            return false;
        }

        let already_coalescing = outbound
            .observed_pressure
            .as_ref()
            .is_some_and(|episode| episode.motion_coalescing);
        if !already_coalescing && sample.queued_bytes < high_water_bytes {
            return false;
        }

        let episode =
            outbound
                .observed_pressure
                .get_or_insert_with(|| WaylandBackpressureEpisode {
                    started: now,
                    high_water_bytes,
                    low_water_bytes,
                    peak_queued_bytes: sample.queued_bytes,
                    send_buffer_bytes: sample.send_buffer_bytes,
                    sampled_events: 0,
                    coalesced_motions: 0,
                    forced_catchups: 0,
                    latest_interface: "wl_pointer".to_owned(),
                    latest_message: "motion".to_owned(),
                    last_warning: None,
                    motion_coalescing: true,
                });
        let starting = !episode.motion_coalescing;
        episode.motion_coalescing = true;
        episode.high_water_bytes = high_water_bytes;
        episode.low_water_bytes = low_water_bytes;
        episode.peak_queued_bytes = episode.peak_queued_bytes.max(sample.queued_bytes);
        episode.send_buffer_bytes = sample.send_buffer_bytes;
        episode.coalesced_motions = episode.coalesced_motions.saturating_add(1);
        episode.latest_interface = "wl_pointer".to_owned();
        episode.latest_message = "motion".to_owned();
        if starting || episode.last_warning.is_none() {
            episode.last_warning = Some(now);
            warn!(
                event = "wayland_client_backpressure",
                pid = self.peer_pid(),
                queued_bytes = sample.queued_bytes,
                send_buffer_bytes = sample.send_buffer_bytes,
                high_water_bytes,
                low_water_bytes,
                coalesced_motions = episode.coalesced_motions,
                "retaining replaceable pointer motion before this client's socket fills"
            );
        }
        true
    }

    pub(super) fn pointer_pressure_has_drained(&self) -> bool {
        let sample = match self.queue_sample() {
            Ok(sample) => sample,
            Err(error) => {
                self.report_queue_observation_failure(&error);
                return false;
            }
        };
        let mut outbound = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(episode) = outbound.observed_pressure.as_ref() else {
            return true;
        };
        if !episode.motion_coalescing || sample.queued_bytes > episode.low_water_bytes {
            return false;
        }
        let episode = outbound.observed_pressure.take().unwrap();
        drop(outbound);
        self.log_backpressure_relieved(episode, sample.queued_bytes, true);
        true
    }

    pub(super) fn note_forced_pointer_catchup(&self) {
        if let Some(episode) = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observed_pressure
            .as_mut()
        {
            episode.forced_catchups = episode.forced_catchups.saturating_add(1);
        }
    }

    fn log_backpressure_relieved(
        &self,
        episode: WaylandBackpressureEpisode,
        queued_bytes: libc::c_int,
        catchup_motion: bool,
    ) {
        info!(
            event = "wayland_client_backpressure_relieved",
            pid = self.peer_pid(),
            duration_ms = crate::clock::measured_since(episode.started).as_millis(),
            queued_bytes,
            peak_queued_bytes = episode.peak_queued_bytes,
            send_buffer_bytes = episode.send_buffer_bytes,
            high_water_bytes = episode.high_water_bytes,
            low_water_bytes = episode.low_water_bytes,
            sampled_events = episode.sampled_events,
            coalesced_motions = episode.coalesced_motions,
            forced_catchups = episode.forced_catchups,
            catchup_motion,
            "the Wayland client drained below its low-water mark"
        );
    }

    /// Must run from wl_client destroy signal before libwayland closes socket_fd so the send queue
    /// can still be sampled.
    fn finish_on_disconnect(&self) {
        let pressure = self
            .outbound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observed_pressure
            .take();
        if let Some(pressure) = pressure {
            match self.queue_sample() {
                Ok(sample) if sample.queued_bytes <= pressure.low_water_bytes => {
                    self.log_backpressure_relieved(pressure, sample.queued_bytes, false);
                }
                sample => {
                    let queued_bytes = sample.map_or(-1, |sample| sample.queued_bytes);
                    warn!(
                        event = "wayland_client_backpressure_disconnect",
                        pid = self.peer_pid(),
                        duration_ms = crate::clock::measured_since(pressure.started).as_millis(),
                        queued_bytes,
                        peak_queued_bytes = pressure.peak_queued_bytes,
                        send_buffer_bytes = pressure.send_buffer_bytes,
                        sampled_events = pressure.sampled_events,
                        coalesced_motions = pressure.coalesced_motions,
                        forced_catchups = pressure.forced_catchups,
                        latest_interface = %pressure.latest_interface,
                        latest_message = %pressure.latest_message,
                        motion_coalescing = pressure.motion_coalescing,
                        "a Wayland connection closed while its outbound socket was backpressured"
                    );
                }
            }
        }
        self.closed.store(true, Ordering::Release);
    }
}

pub struct ClientState {
    pub(super) compositor: CompositorClientState,
    /// Launch identity settled when the socket is accepted (or via kernel-reported peer ancestry on
    /// the account socket), never from client-controlled app_id.
    pub(super) application: Option<ApplicationConnectionIdentity>,
    pub(super) peer_pid: Option<u32>,
    pub(super) peer_process: Option<Arc<SocketPeerProcess>>,
    /// The input this connection was handed and its main thread's clock, for
    /// the frames the broker measures without the client's help.
    pub(super) frame_clocks: Mutex<ClientFrameClocks>,
    /// The account what this client makes the broker keep is charged to;
    /// nothing for the one shared by connections no launch is found for.
    pub(super) descriptor_account: Option<Arc<LaunchDescriptorAccount>>,
    /// What the connection itself is charged, given back with it.
    _descriptor_charge: Option<DescriptorCharge>,
}

impl ClientState {
    pub(super) fn for_application(application: Option<ApplicationConnectionIdentity>) -> Self {
        Self {
            compositor: CompositorClientState::default(),
            application,
            peer_pid: None,
            peer_process: None,
            frame_clocks: Mutex::new(ClientFrameClocks::default()),
            descriptor_account: None,
            _descriptor_charge: None,
        }
    }

    pub(super) fn for_launch_helper(account: Arc<LaunchDescriptorAccount>) -> Self {
        Self {
            descriptor_account: Some(account),
            ..Self::for_application(None)
        }
    }

    #[cfg(test)]
    pub(super) fn with_peer(
        application: Option<ApplicationConnectionIdentity>,
        peer_pid: Option<u32>,
        peer_process: Option<Arc<SocketPeerProcess>>,
    ) -> Arc<Self> {
        Self::for_admitted_socket(application, None, peer_pid, peer_process)
    }

    fn for_admitted_socket(
        application: Option<ApplicationConnectionIdentity>,
        charge: Option<DescriptorCharge>,
        peer_pid: Option<u32>,
        peer_process: Option<Arc<SocketPeerProcess>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            compositor: CompositorClientState::default(),
            application,
            peer_pid,
            peer_process,
            frame_clocks: Mutex::new(ClientFrameClocks::default()),
            descriptor_account: charge.as_ref().map(|charge| Arc::clone(charge.account())),
            _descriptor_charge: charge,
        })
    }

    pub(super) fn observed_peer_process(&self) -> Option<ObservedProcess> {
        self.peer_process.as_ref()?.observe()
    }
}

impl Default for ClientState {
    fn default() -> Self {
        Self::for_application(None)
    }
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        match reason {
            DisconnectReason::ConnectionClosed => {
                // System libwayland maps both orderly close and event-send failures to
                // ConnectionClosed.
                info!(
                    event = "wayland_client_disconnected",
                    client = ?client_id,
                    reason = "connection_closed"
                );
            }
            DisconnectReason::ProtocolError(error) => {
                // Rust backends retain the fatal error until DisconnectReason::ProtocolError; the
                // system libwayland backend reports it only via the protocol logger installed below
                // before destroying the client.
                error!(
                    event = "wayland_client_protocol_error",
                    client = ?client_id,
                    interface = %error.object_interface,
                    object_id = error.object_id,
                    code = error.code,
                    message = %error.message,
                    "disconnecting a Wayland client after a fatal protocol error"
                );
            }
        }
    }
}

// Mirrors wayland-server-core.h ABI because wayland-backend lacks protocol logger bindings.
#[repr(C)]
struct WlProtocolMessage {
    name: *const libc::c_char,
    _signature: *const libc::c_char,
    _types: *const *const libc::c_void,
}

#[repr(C)]
union WlProtocolArgument {
    uint: u32,
    string: *const libc::c_char,
    object: *const libc::c_void,
}

#[repr(C)]
struct WlProtocolLoggerMessage {
    resource: *mut libc::c_void,
    _message_opcode: libc::c_int,
    message: *const WlProtocolMessage,
    arguments_count: libc::c_int,
    arguments: *const WlProtocolArgument,
}

type WlProtocolLoggerCallback =
    unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *const WlProtocolLoggerMessage);

#[repr(C)]
struct WlList {
    prev: *mut WlList,
    next: *mut WlList,
}

type WlNotifyFunc = unsafe extern "C" fn(*mut WlListener, *mut libc::c_void);

#[repr(C)]
struct WlListener {
    link: WlList,
    notify: WlNotifyFunc,
}

#[repr(C)]
struct ClientCreatedListener {
    listener: WlListener,
    clients: Arc<WaylandClientRegistry>,
}

#[repr(C)]
struct ClientDestroyListener {
    listener: WlListener,
    fd: RawFd,
    clients: Weak<WaylandClientRegistry>,
    backpressure: Arc<WaylandClientBackpressure>,
}

#[link(name = "wayland-server")]
unsafe extern "C" {
    fn wl_display_add_protocol_logger(
        display: *mut libc::c_void,
        callback: WlProtocolLoggerCallback,
        user_data: *mut libc::c_void,
    ) -> *mut libc::c_void;
    fn wl_protocol_logger_destroy(logger: *mut libc::c_void);
    fn wl_display_add_client_created_listener(
        display: *mut libc::c_void,
        listener: *mut WlListener,
    );
    fn wl_client_add_destroy_listener(client: *mut libc::c_void, listener: *mut WlListener);
    fn wl_list_remove(elm: *mut WlList);
    fn wl_resource_get_client(resource: *mut libc::c_void) -> *mut libc::c_void;
    fn wl_resource_get_id(resource: *mut libc::c_void) -> u32;
    fn wl_resource_get_class(resource: *mut libc::c_void) -> *const libc::c_char;
    fn wl_client_get_credentials(
        client: *mut libc::c_void,
        pid: *mut libc::pid_t,
        uid: *mut libc::uid_t,
        gid: *mut libc::gid_t,
    );
    fn wl_client_get_fd(client: *mut libc::c_void) -> libc::c_int;
}

/// Owns display-wide protocol/client hooks until just before display destruction. Hooking
/// wl_display_add_client_created_listener guarantees all clients (accepted, Xwayland, drag bridges,
/// socketpairs) get socket buffer sizing and backpressure registration automatically.
pub(super) struct WaylandDisplayObserver {
    logger: *mut libc::c_void,
    client_created: *mut ClientCreatedListener,
    clients: Arc<WaylandClientRegistry>,
}

#[cfg(test)]
pub(super) static WAYLAND_PROTOCOL_ERRORS_OBSERVED: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
pub(super) static LOCAL_SOCKET_TEST_LOCK: Mutex<()> = Mutex::new(());
static WAYLAND_EVENTS_OBSERVED: AtomicUsize = AtomicUsize::new(0);

impl WaylandDisplayObserver {
    pub(super) fn install(display: &DisplayHandle) -> Result<Self> {
        let display = display.backend_handle().display_ptr().cast();
        let clients = Arc::new(Mutex::new(HashMap::new()));
        // SAFETY: the system backend owns `display` for at least as long as
        // this guard, `clients` has a stable allocation retained by the guard,
        // and the callback does not retain any borrowed message.
        let logger = unsafe {
            wl_display_add_protocol_logger(
                display,
                log_wayland_protocol_error,
                Arc::as_ptr(&clients).cast_mut().cast(),
            )
        };
        if logger.is_null() {
            return Err(io::Error::last_os_error())
                .context("install Wayland protocol error logger");
        }
        let client_created = Box::into_raw(Box::new(ClientCreatedListener {
            listener: WlListener {
                link: WlList {
                    prev: std::ptr::null_mut(),
                    next: std::ptr::null_mut(),
                },
                notify: on_wayland_client_created,
            },
            clients: Arc::clone(&clients),
        }));
        // SAFETY: `display` outlives this guard, `client_created` has a stable
        // heap address until `Drop` unlinks and frees it, and `listener` is at
        // offset 0 of `#[repr(C)] ClientCreatedListener`.
        unsafe {
            wl_display_add_client_created_listener(display, &raw mut (*client_created).listener);
        }
        Ok(Self {
            logger,
            client_created,
            clients,
        })
    }

    pub(super) fn clients(&self) -> Arc<WaylandClientRegistry> {
        Arc::clone(&self.clients)
    }
}

impl Drop for WaylandDisplayObserver {
    fn drop(&mut self) {
        // SAFETY: `self.client_created` was linked into the live display's
        // client-created signal in `install` and has not been removed yet.
        unsafe {
            wl_list_remove(&raw mut (*self.client_created).listener.link);
            drop(Box::from_raw(self.client_created));
        }
        // SAFETY: this pointer came from `wl_display_add_protocol_logger`, is
        // still attached to the live display, and this guard destroys it once.
        unsafe { wl_protocol_logger_destroy(self.logger) };
    }
}

/// Enlarges the send buffer and registers backpressure tracking for every
/// client created on this display.
unsafe extern "C" fn on_wayland_client_created(
    listener: *mut WlListener,
    client: *mut libc::c_void,
) {
    if listener.is_null() || client.is_null() {
        return;
    }
    // SAFETY: `listener` is the first field of `#[repr(C)] ClientCreatedListener`,
    // kept alive by `WaylandDisplayObserver` until unlinked in `Drop`.
    let created = unsafe { &*listener.cast::<ClientCreatedListener>() };
    // SAFETY: libwayland passes the newly created live `wl_client`.
    let fd = unsafe { wl_client_get_fd(client) };
    if fd < 0 {
        return;
    }
    let (mut pid, mut uid, mut gid) = (-1, u32::MAX, u32::MAX);
    // SAFETY: `client` is valid; libwayland fills credentials captured at
    // `wl_client_create` time.
    unsafe { wl_client_get_credentials(client, &mut pid, &mut uid, &mut gid) };
    let peer_pid = u32::try_from(pid).ok().filter(|&pid| pid > 0);
    match configure_wayland_socket_send_buffer(fd) {
        Ok(send_buffer_bytes) => debug!(
            event = "wayland_client_send_buffer_configured",
            pid = peer_pid.map_or(-1, i64::from),
            send_buffer_bytes
        ),
        Err(error) => warn!(
            event = "wayland_client_send_buffer_configuration_failed",
            pid = peer_pid.map_or(-1, i64::from),
            %error,
            "continuing with the kernel's default Wayland send buffer"
        ),
    }
    let backpressure = Arc::new(WaylandClientBackpressure::new(fd, peer_pid));
    created
        .clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(fd, Arc::downgrade(&backpressure));
    let destroy = Box::into_raw(Box::new(ClientDestroyListener {
        listener: WlListener {
            link: WlList {
                prev: std::ptr::null_mut(),
                next: std::ptr::null_mut(),
            },
            notify: on_wayland_client_destroyed,
        },
        fd,
        clients: Arc::downgrade(&created.clients),
        backpressure,
    }));
    // SAFETY: `client` is live; libwayland will invoke `on_wayland_client_destroyed`
    // once before closing `fd` and freeing `client`, reclaiming `destroy`.
    unsafe {
        wl_client_add_destroy_listener(client, &raw mut (*destroy).listener);
    }
}

/// Unregisters a client's backpressure entry and reports any active episode
/// before libwayland closes its socket descriptor.
unsafe extern "C" fn on_wayland_client_destroyed(
    listener: *mut WlListener,
    _client: *mut libc::c_void,
) {
    if listener.is_null() {
        return;
    }
    // SAFETY: `listener` is the first field of the `Box<ClientDestroyListener>`
    // attached in `on_wayland_client_created`; unlinking it during libwayland's
    // safe destroy-signal iteration transfers ownership back to Rust once.
    let destroy = unsafe {
        wl_list_remove(&raw mut (*listener).link);
        Box::from_raw(listener.cast::<ClientDestroyListener>())
    };
    if let Some(clients) = destroy.clients.upgrade() {
        let mut map = clients
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(&destroy.fd)
            .is_some_and(|existing| Weak::as_ptr(existing) == Arc::as_ptr(&destroy.backpressure))
        {
            map.remove(&destroy.fd);
        }
    }
    destroy.backpressure.finish_on_disconnect();
}

pub(super) fn backpressure_for_resource(
    clients: &WaylandClientRegistry,
    resource: &impl Resource,
) -> Option<Arc<WaylandClientBackpressure>> {
    let ptr = resource.id().as_ptr();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ObjectId::as_ptr` returns non-null only while `resource` is
    // alive on this single-threaded Wayland display.
    let client = unsafe { wl_resource_get_client(ptr.cast()) };
    if client.is_null() {
        return None;
    }
    // SAFETY: `client` is the live owner of `resource`.
    let fd = unsafe { wl_client_get_fd(client) };
    if fd < 0 {
        return None;
    }
    clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&fd)
        .and_then(Weak::upgrade)
}

pub(super) fn client_socket_fd(display: &DisplayHandle, client: &ClientId) -> Option<RawFd> {
    let backend = display.backend_handle();
    let interface =
        <::wayland_client::protocol::wl_display::WlDisplay as ::wayland_client::Proxy>::interface();
    let object = backend
        .object_for_protocol_id(client.clone(), interface, 1)
        .ok()?;
    let ptr = object.as_ptr();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `object` is the live `wl_display` resource (protocol id 1) of
    // this client.
    let wl_client = unsafe { wl_resource_get_client(ptr.cast()) };
    if wl_client.is_null() {
        return None;
    }
    // SAFETY: `wl_client` is live while `object` is alive.
    let fd = unsafe { wl_client_get_fd(wl_client) };
    (fd >= 0).then_some(fd)
}

pub(super) fn backpressure_for_client(
    clients: &WaylandClientRegistry,
    display: &DisplayHandle,
    client: &ClientId,
) -> Option<Arc<WaylandClientBackpressure>> {
    let fd = client_socket_fd(display, client)?;
    clients
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&fd)
        .and_then(Weak::upgrade)
}

/// Record fatal `wl_display.error` events and sample server-to-client socket
/// pressure. Libwayland can disconnect a client when a nonblocking event send
/// reaches `EAGAIN`; that path emits no `wl_display.error`, so protocol-error
/// logging alone cannot explain it after the fact.
unsafe extern "C" fn log_wayland_protocol_error(
    user_data: *mut libc::c_void,
    direction: libc::c_int,
    message: *const WlProtocolLoggerMessage,
) {
    const WL_PROTOCOL_LOGGER_EVENT: libc::c_int = 1;
    if direction != WL_PROTOCOL_LOGGER_EVENT || message.is_null() {
        return;
    }
    // SAFETY: libwayland guarantees the logger message and its descriptor for
    // the duration of this callback; null checks cover allocation failures.
    let message = unsafe { &*message };
    if message.resource.is_null() || message.message.is_null() {
        return;
    }
    unsafe { observe_wayland_client_backpressure(user_data, message) };
    if message.arguments_count != 3 || message.arguments.is_null() {
        return;
    }
    let name = unsafe { (*message.message).name };
    if name.is_null() || unsafe { CStr::from_ptr(name) }.to_bytes() != b"error" {
        return;
    }
    let resource_class = unsafe { wl_resource_get_class(message.resource) };
    if resource_class.is_null()
        || unsafe { CStr::from_ptr(resource_class) }.to_bytes() != b"wl_display"
    {
        return;
    }

    // `wl_display.error` is `(object, uint, string)`. All pointers are valid
    // only for this call, so turn them into owned diagnostics immediately.
    let object = unsafe { (*message.arguments.add(0)).object.cast_mut() };
    let code = unsafe { (*message.arguments.add(1)).uint };
    let detail = unsafe { (*message.arguments.add(2)).string };
    let interface = if object.is_null() {
        "unknown".into()
    } else {
        let class = unsafe { wl_resource_get_class(object) };
        if class.is_null() {
            "unknown".into()
        } else {
            unsafe { CStr::from_ptr(class) }.to_string_lossy()
        }
    };
    let object_id = if object.is_null() {
        0
    } else {
        unsafe { wl_resource_get_id(object) }
    };
    let detail = if detail.is_null() {
        "unavailable".into()
    } else {
        unsafe { CStr::from_ptr(detail) }.to_string_lossy()
    };
    let client = unsafe { wl_resource_get_client(message.resource) };
    let (mut pid, mut uid, mut gid) = (-1, u32::MAX, u32::MAX);
    if !client.is_null() {
        unsafe { wl_client_get_credentials(client, &mut pid, &mut uid, &mut gid) };
    }
    error!(
        event = "wayland_protocol_error_sent",
        pid,
        uid,
        gid,
        interface = %interface,
        object_id,
        code,
        message = %detail,
        "a fatal protocol error will disconnect this Wayland client"
    );
    #[cfg(test)]
    WAYLAND_PROTOCOL_ERRORS_OBSERVED.fetch_add(1, Ordering::SeqCst);
}

/// Sample one client's kernel send queue without retaining protocol payloads.
/// Interface and event names are static protocol metadata; no window title,
/// application identity, command, or other user content enters the record.
unsafe fn observe_wayland_client_backpressure(
    registry: *mut libc::c_void,
    message: &WlProtocolLoggerMessage,
) {
    if WAYLAND_EVENTS_OBSERVED.fetch_add(1, Ordering::Relaxed) & WAYLAND_BACKPRESSURE_SAMPLE_MASK
        != 0
    {
        return;
    }
    let client = unsafe { wl_resource_get_client(message.resource) };
    if client.is_null() {
        return;
    }
    let fd = unsafe { wl_client_get_fd(client) };
    if fd < 0 {
        return;
    }
    let Ok(sample) = wayland_socket_queue(fd) else {
        return;
    };
    if registry.is_null() {
        return;
    }
    // SAFETY: the logger guard retains this exact Arc allocation until after
    // it destroys the C logger and no callback can run again.
    let registry = unsafe { &*(registry.cast::<WaylandClientRegistry>()) };
    let state = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&fd)
        .and_then(Weak::upgrade);
    let Some(state) = state else {
        return;
    };
    let interface = unsafe { wl_resource_get_class(message.resource) };
    let name = unsafe { (*message.message).name };
    state.note_protocol_queue(
        sample,
        bounded_protocol_name(interface),
        bounded_protocol_name(name),
    );
}

pub(super) fn inject_startup_fault() -> Result<()> {
    #[cfg(feature = "fault-injection")]
    match std::env::var("SEEDDESK_FAULT").as_deref() {
        Ok("startup-error") => bail!("injected startup error"),
        Ok("startup-panic") => panic!("injected startup panic"),
        _ => {}
    }
    Ok(())
}

pub(super) fn insert_wayland_sources(
    event_loop: &mut EventLoop<'static, Runtime>,
    display: Display<WaylandState>,
) -> Result<OsString> {
    let name = OsString::from("wayland-1");
    let path = service_runtime_directory()?.join(&name);
    let listener =
        crate::unix_socket::bind_fresh(&path).context("create account Wayland socket")?;
    listener.set_nonblocking(true)?;
    insert_wayland_listener(&event_loop.handle(), listener, WaylandSocketOrigin::Account)
        .context("insert account Wayland listener")?;
    insert_wayland_display_source(event_loop, display)?;
    Ok(name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaylandSocketOrigin {
    /// The account's own socket, which no launch was given: a connection
    /// there belongs to the launch whose process tree the connecting process
    /// descends from, if any.
    Account,
    /// The socket the broker bound for one launch and named in its
    /// `WAYLAND_DISPLAY`.
    Launch(DesktopApplicationInstance),
}

/// What the listeners on the broker's loop share: for the moment the
/// descriptor table is full, and for the pause after a listener took its
/// bound of connections in one turn. Kept on the main thread.
pub(super) struct WaylandAccepting {
    /// Spare fd dropped on EMFILE so waiting peers can be accepted and closed instead of spinning
    /// the readable listener.
    spare: Option<File>,
    /// Connections have been closed for want of a descriptor, and none was
    /// admitted since.
    refusing: bool,
    /// Listeners that stopped watching because even the spare was gone.
    disabled: Vec<RegistrationToken>,
    /// Listeners that took [`MAX_ACCEPTS_PER_TURN`] connections in one turn
    /// and are not watched until `resume` fires.
    paused: Vec<RegistrationToken>,
    /// The one loop timer that watches the paused listeners again, while
    /// any is paused.
    resume: Option<RegistrationToken>,
}

impl WaylandAccepting {
    pub(super) fn new() -> Self {
        Self {
            spare: open_spare_descriptor(),
            ..Self::empty()
        }
    }

    /// Stands in while a listener that is accepting holds the real one.
    fn empty() -> Self {
        Self {
            spare: None,
            refusing: false,
            disabled: Vec::new(),
            paused: Vec::new(),
            resume: None,
        }
    }
}

fn open_spare_descriptor() -> Option<File> {
    File::open("/dev/null").ok()
}

/// Cap on connections accepted per listener per loop turn so a tight reconnect loop cannot starve
/// input, frame, and other sources; ordinary apps open only a few at a time.
pub(super) const MAX_ACCEPTS_PER_TURN: usize = 16;

/// Cooldown before re-enabling a listener that hit MAX_ACCEPTS_PER_TURN, throttling reconnect
/// floods and letting the event loop sleep instead of spinning.
const ACCEPT_BOUND_PAUSE: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcceptTurn {
    /// No connection waits any more, or the listener failed: it stays
    /// watched.
    Drained,
    /// It took [`MAX_ACCEPTS_PER_TURN`] connections, and more may wait: it
    /// pauses for [`ACCEPT_BOUND_PAUSE`].
    Bounded,
    /// The table is full and the spare is gone: it is watched again only
    /// once a descriptor is free.
    NoSpare,
}

/// On EMFILE, drop spare to accept-and-close peers; Linux allocates the fd before checking the
/// queue, so only EAGAIN with spare free proves drained.
fn accept_wayland_connections(
    listener: &UnixListener,
    name: &'static str,
    accepting: &mut WaylandAccepting,
    mut admit: impl FnMut(UnixStream),
) -> AcceptTurn {
    let mut refused = 0_u64;
    // Each pass counts, whatever it brought: an interruption, or a
    // connection closed through the spare.
    let mut answer = AcceptTurn::Bounded;
    for _ in 0..MAX_ACCEPTS_PER_TURN {
        match listener.accept() {
            Ok((stream, _)) => {
                accepting.refusing = false;
                admit(stream);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                answer = AcceptTurn::Drained;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if seeddesk_core::descriptor_limit::is_exhaustion(&error) => {
                let Some(spare) = accepting.spare.take() else {
                    answer = AcceptTurn::NoSpare;
                    break;
                };
                drop(spare);
                let retried = listener.accept();
                let empty =
                    matches!(&retried, Err(error) if error.kind() == io::ErrorKind::WouldBlock);
                refused += u64::from(retried.is_ok());
                drop(retried);
                accepting.spare = open_spare_descriptor();
                if empty {
                    answer = AcceptTurn::Drained;
                    break;
                }
            }
            Err(error) => {
                warn!(event = "wayland_socket_accept_failed", listener = name, %error);
                answer = AcceptTurn::Drained;
                break;
            }
        }
    }
    if (refused > 0 || answer == AcceptTurn::NoSpare)
        && !std::mem::replace(&mut accepting.refusing, true)
    {
        warn!(
            event = "wayland_socket_descriptors_exhausted",
            listener = name,
            refused,
            "the display server has no descriptor left for new connections"
        );
    }
    answer
}

pub(super) fn insert_wayland_listener(
    loop_handle: &LoopHandle<'static, Runtime>,
    listener: UnixListener,
    origin: WaylandSocketOrigin,
) -> Result<RegistrationToken> {
    let name = match origin {
        WaylandSocketOrigin::Account => "account",
        WaylandSocketOrigin::Launch(_) => "launch",
    };
    // Known once the source is inserted, before the loop can dispatch it.
    let own = Rc::new(Cell::new(None));
    let inserted = Rc::clone(&own);
    // Must stay Mode::Level so connections left past MAX_ACCEPTS_PER_TURN re-trigger once
    // re-enabled.
    let token = loop_handle
        .insert_source(
            Generic::new(listener, Interest::READ, Mode::Level),
            move |_, listener, runtime| {
                Ok(runtime.accept_listener_connections(
                    listener.as_ref(),
                    name,
                    own.get(),
                    |runtime, stream| accept_wayland_client(stream, origin, runtime),
                ))
            },
        )
        .map_err(|error| anyhow!("insert a Wayland listener: {error}"))?;
    inserted.set(Some(token));
    Ok(token)
}

/// Attributes connections by launch socket or direct ancestry; never trust process groups (any
/// session process can join one).
pub(super) fn accept_wayland_client(
    stream: UnixStream,
    origin: WaylandSocketOrigin,
    runtime: &mut Runtime,
) {
    {
        let peer_pid = unix_peer_pid(&stream);
        let peer_process = SocketPeerProcess::capture(&stream);
        let application = match origin {
            WaylandSocketOrigin::Launch(instance) => {
                runtime.application_identity_for_launch(instance)
            }
            WaylandSocketOrigin::Account => peer_process
                .as_ref()
                .and_then(|peer| {
                    peer.inspect_while_live(|identity| {
                        runtime.application_identity_by_ancestry(identity.pid)
                    })
                })
                .flatten(),
        };
        match &peer_pid {
            Ok(pid) => info!(
                event = "wayland_client_connected",
                pid,
                application_id = ?application.as_ref().map(|identity| identity.application_id.as_str()),
                launch_pid = ?application.as_ref().map(|identity| identity.launch_pid)
            ),
            Err(error) => warn!(
                event = "wayland_client_credentials_failed",
                %error,
                "the client remains isolated from registered application identity"
            ),
        }
        admit_wayland_client(stream, application, peer_pid.ok(), peer_process, runtime);
    }
}

fn admit_wayland_client(
    stream: UnixStream,
    application: Option<ApplicationConnectionIdentity>,
    peer_pid: Option<u32>,
    peer_process: Option<Arc<SocketPeerProcess>>,
    runtime: &mut Runtime,
) {
    {
        let Some(charge) = runtime.wayland.admit_connection(application.as_ref()) else {
            return;
        };
        if let Some(identity) = &application {
            runtime.wayland.note_launch_connected(identity);
        }
        let client_state =
            ClientState::for_admitted_socket(application, Some(charge), peer_pid, peer_process);
        if let Err(error) = runtime
            .wayland
            .display_handle
            .insert_client(stream, client_state)
        {
            warn!(event = "wayland_client_rejected", %error);
        }
    }
}

/// Admits a headless-harness connection for application without peer-PID resolution, because
/// harness clients run as threads of the test process.
#[cfg(test)]
pub(super) fn admit_headless_client(
    stream: UnixStream,
    application: Option<ApplicationConnectionIdentity>,
    runtime: &mut Runtime,
) {
    admit_wayland_client(stream, application, None, None, runtime);
}

/// Ends one live client by posting `wl_display.no_memory` on its display
/// object: libwayland sends the error and retires the connection itself, as
/// for any protocol error, the next time it serves the client.
pub(super) fn post_display_no_memory(display: &DisplayHandle, client: &ClientId, message: &str) {
    let backend = display.backend_handle();
    let interface =
        <::wayland_client::protocol::wl_display::WlDisplay as ::wayland_client::Proxy>::interface();
    let Ok(object) = backend.object_for_protocol_id(client.clone(), interface, 1) else {
        return;
    };
    let message = std::ffi::CString::new(message).unwrap_or_default();
    backend.post_error(
        object,
        ::wayland_client::protocol::wl_display::Error::NoMemory as u32,
        message,
    );
}

pub(super) fn insert_wayland_display_source(
    event_loop: &mut EventLoop<'static, Runtime>,
    display: Display<WaylandState>,
) -> Result<()> {
    event_loop
        .handle()
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, runtime| {
                // SAFETY: the Display remains owned by this calloop source for its full lifetime.
                let dispatched =
                    unsafe { display.get_mut().dispatch_clients(&mut runtime.wayland) };
                // Flush after dispatch_clients because a new resource's destructor only finishes
                // after the native dispatcher installs its data.
                runtime.wayland.source_colors.protocol.flush_pending();
                dispatched.map_err(io::Error::other)?;
                if runtime.wayland.take_source_color_content_change() {
                    runtime.invalidate_source_color_content();
                    runtime.redraw_all();
                }
                runtime.import_pending_dmabufs();
                // Must precede forward_window_state_requests so activation un-minimizes before a
                // paired maximize runs.
                runtime.forward_client_events();
                runtime.forward_window_state_requests();
                runtime.ensure_drag_bridges();
                // Must precede forward_pending_window_move because xdg-toplevel-drag often maps and
                // moves in the same dispatch.
                runtime.place_what_clients_brought();
                runtime.forward_pending_window_move();
                runtime.forward_native_idle_inhibitor_change();
                runtime.forward_input_method_change();
                runtime.forward_target_geometry_change();
                runtime.forward_pointer_assistance();
                // Run in the same dispatch so a newly locked pointer cannot drift for a loop turn.
                runtime.synchronize_pointer_constraint();
                runtime.resume_wayland_listeners();
                Ok(PostAction::Continue)
            },
        )
        .context("insert Wayland display")?;
    Ok(())
}

impl Runtime {
    /// Shared accept path for Wayland sockets and the :0 dispatcher, enforcing MAX_ACCEPTS_PER_TURN
    /// pausing and full-fd-table spare recovery; own is disabled when paused or out of spares.
    pub(in crate::compositor) fn accept_listener_connections(
        &mut self,
        listener: &UnixListener,
        name: &'static str,
        own: Option<RegistrationToken>,
        mut admit: impl FnMut(&mut Runtime, UnixStream),
    ) -> PostAction {
        let mut accepting =
            std::mem::replace(&mut self.wayland_accepting, WaylandAccepting::empty());
        let turn = accept_wayland_connections(listener, name, &mut accepting, |stream| {
            admit(self, stream);
        });
        self.wayland_accepting = accepting;
        match (turn, own) {
            (AcceptTurn::Drained, _) | (AcceptTurn::Bounded, None) => PostAction::Continue,
            (AcceptTurn::NoSpare, own) => {
                self.wayland_accepting.disabled.extend(own);
                PostAction::Disable
            }
            (AcceptTurn::Bounded, Some(own)) => {
                // Without the timer nothing would watch it again, so it
                // stays watched and pauses for no time at all.
                if !self.listener_resume_timer() {
                    return PostAction::Continue;
                }
                self.wayland_accepting.paused.push(own);
                PostAction::Disable
            }
        }
    }

    fn listener_resume_timer(&mut self) -> bool {
        if self.wayland_accepting.resume.is_some() {
            return true;
        }
        let timer = self.loop_handle.insert_source(
            Timer::from_duration(ACCEPT_BOUND_PAUSE),
            |_, _, runtime| {
                runtime.wayland_accepting.resume = None;
                runtime.resume_paused_listeners();
                TimeoutAction::Drop
            },
        );
        match timer {
            Ok(timer) => {
                self.wayland_accepting.resume = Some(timer);
                true
            }
            Err(error) => {
                warn!(event = "wayland_listener_pause_unavailable", %error);
                false
            }
        }
    }

    pub(in crate::compositor) fn resume_paused_listeners(&mut self) {
        for listener in std::mem::take(&mut self.wayland_accepting.paused) {
            if let Err(error) = self.loop_handle.enable(&listener) {
                debug!(event = "wayland_listener_not_resumed", %error);
            }
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn paused_listeners(&self) -> usize {
        self.wayland_accepting.paused.len()
    }

    #[cfg(test)]
    pub(in crate::compositor) fn withdraw_listener_resume_timer(&mut self) -> bool {
        let Some(timer) = self.wayland_accepting.resume.take() else {
            return false;
        };
        self.loop_handle.remove(timer);
        true
    }

    pub(in crate::compositor) fn remove_listener(&mut self, listener: RegistrationToken) {
        self.loop_handle.remove(listener);
        let accepting = &mut self.wayland_accepting;
        accepting.disabled.retain(|disabled| *disabled != listener);
        accepting.paused.retain(|paused| *paused != listener);
    }

    fn resume_wayland_listeners(&mut self) {
        let accepting = &mut self.wayland_accepting;
        if accepting.disabled.is_empty() {
            return;
        }
        if accepting.spare.is_none() {
            accepting.spare = open_spare_descriptor();
        }
        if accepting.spare.is_none() {
            return;
        }
        for listener in std::mem::take(&mut accepting.disabled) {
            // A listener withdrawn meanwhile is no longer known here.
            if let Err(error) = self.loop_handle.enable(&listener) {
                debug!(event = "wayland_listener_not_resumed", %error);
            }
        }
    }
}

pub(super) fn expose_wayland_socket(name: &OsString, session_uid: u32) -> Result<PathBuf> {
    let runtime_directory = service_runtime_directory()?;
    fs::set_permissions(&runtime_directory, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("make {} traversable", runtime_directory.display()))?;
    let socket_path = runtime_directory.join(name);
    crate::broker_credentials::assign_socket_owner(&socket_path, session_uid)
        .with_context(|| format!("assign {} to the desktop user", socket_path.display()))?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict {} to the desktop user", socket_path.display()))?;
    info!(
        event = "wayland_socket_exposed",
        path = %socket_path.display(),
        uid = session_uid
    );
    Ok(socket_path)
}

/// The broker's Wayland listener is Smithay's, over the patched
/// `wayland-backend` (`third-party/wayland-backend`), and so is the lock file
/// beside the socket that says whether a live server still holds it.
#[cfg(test)]
mod listening_socket_tests {
    #[test]
    fn preserved_wayland_socket_and_lock_are_acquired_fresh_or_refuse_a_live_holder() {
        use smithay::reexports::wayland_server;
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("wayland-1");
        let lock = path.with_extension("lock");
        // Keep old open so the filesystem cannot reuse its inode number for the replacement.
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        old.set_nonblocking(true).unwrap();
        let previous = std::fs::metadata(&path).unwrap().ino();
        seeddesk_atomic_file::write(&lock, "an old PID is never session state").unwrap();
        let listener = wayland_server::ListeningSocket::bind_absolute(path.clone()).unwrap();
        assert_ne!(previous, std::fs::metadata(&path).unwrap().ino());
        assert!(std::fs::read(&lock).unwrap().is_empty());
        assert!(matches!(
            wayland_server::ListeningSocket::bind_absolute(path.clone()),
            Err(wayland_server::BindError::AlreadyInUse)
        ));
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        assert!(listener.accept().unwrap().is_some());
        assert_eq!(
            old.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(listener);
        // The old bytes provide no ownership; only a newly acquired flock
        // authorizes the next bind after the prior descriptor holder exits.
        seeddesk_atomic_file::write(&lock, "stale lock content").unwrap();
        let next = wayland_server::ListeningSocket::bind_absolute(path.clone()).unwrap();
        assert!(std::fs::read(&lock).unwrap().is_empty());
        assert!(next.accept().unwrap().is_none());
    }
}

#[cfg(test)]
mod accept_bound_tests {
    use super::*;

    #[test]
    fn a_listener_takes_at_most_its_bound_per_turn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wayland-test");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let _clients = (0..2 * MAX_ACCEPTS_PER_TURN + 8)
            .map(|_| UnixStream::connect(&path).unwrap())
            .collect::<Vec<_>>();
        let mut accepting = WaylandAccepting::new();
        let turns = (0..4)
            .map(|_| {
                let mut admitted = 0;
                let answer = accept_wayland_connections(&listener, "test", &mut accepting, |_| {
                    admitted += 1;
                });
                (admitted, answer)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            turns,
            [
                (MAX_ACCEPTS_PER_TURN, AcceptTurn::Bounded),
                (MAX_ACCEPTS_PER_TURN, AcceptTurn::Bounded),
                (8, AcceptTurn::Drained),
                (0, AcceptTurn::Drained),
            ]
        );
    }
}

#[cfg(test)]
pub(in crate::compositor) mod full_table_tests {
    use super::*;
    use std::io::Read;

    /// Lowers RLIMIT_NOFILE and exhausts the process fd table; safe because each test runs in its
    /// own process.
    pub(in crate::compositor) fn fill_descriptors() -> Vec<OwnedFd> {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls read or fill exactly this structure.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            limit.rlim_cur = 256.min(limit.rlim_max);
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
        }
        let source = File::open("/dev/null").unwrap();
        let mut held = vec![OwnedFd::from(source)];
        loop {
            // SAFETY: fcntl returns one new descriptor, owned here.
            let copy = unsafe { libc::fcntl(held[0].as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            if copy < 0 {
                let error = io::Error::last_os_error();
                assert!(
                    seeddesk_core::descriptor_limit::is_exhaustion(&error),
                    "{error}"
                );
                return held;
            }
            // SAFETY: fcntl just returned it, and nothing else owns it.
            held.push(unsafe { std::os::fd::FromRawFd::from_raw_fd(copy) });
        }
    }

    fn waiting_listener(directory: &Path) -> (UnixListener, UnixStream) {
        let path = directory.join("wayland-test");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = UnixStream::connect(&path).unwrap();
        (listener, client)
    }

    #[test]
    fn a_connection_waiting_on_a_full_table_is_closed_and_the_spare_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let (listener, mut client) = waiting_listener(directory.path());
        let mut accepting = WaylandAccepting::new();
        let held = fill_descriptors();

        let mut admitted = 0;
        let answer =
            accept_wayland_connections(&listener, "test", &mut accepting, |_| admitted += 1);
        assert_eq!(answer, AcceptTurn::Drained);
        assert_eq!(admitted, 0);
        assert!(accepting.spare.is_some(), "the spare was not opened again");
        assert_eq!(client.read(&mut [0_u8; 1]).unwrap(), 0);
        assert_eq!(
            listener.accept().unwrap_err().raw_os_error(),
            Some(libc::EMFILE),
            "the table was no longer full"
        );

        // Nobody waits any more, which a full table hides until the spare's
        // number is free.
        let answer =
            accept_wayland_connections(&listener, "test", &mut accepting, |_| admitted += 1);
        assert_eq!((answer, admitted), (AcceptTurn::Drained, 0));
        assert!(accepting.spare.is_some(), "the spare was not opened again");

        drop(held);
        let _next = UnixStream::connect(directory.path().join("wayland-test")).unwrap();
        let answer =
            accept_wayland_connections(&listener, "test", &mut accepting, |_| admitted += 1);
        assert_eq!((answer, admitted), (AcceptTurn::Drained, 1));
    }

    #[test]
    fn a_full_table_refuses_at_most_the_bound_per_turn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wayland-test");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut clients = (0..MAX_ACCEPTS_PER_TURN + 4)
            .map(|_| {
                let client = UnixStream::connect(&path).unwrap();
                client.set_nonblocking(true).unwrap();
                client
            })
            .collect::<Vec<_>>();
        let mut accepting = WaylandAccepting::new();
        let held = fill_descriptors();

        let mut admitted = 0;
        let answer =
            accept_wayland_connections(&listener, "test", &mut accepting, |_| admitted += 1);
        assert_eq!((answer, admitted), (AcceptTurn::Bounded, 0));
        for client in &mut clients[..MAX_ACCEPTS_PER_TURN] {
            assert_eq!(client.read(&mut [0_u8; 1]).unwrap(), 0);
        }
        assert_eq!(
            clients[MAX_ACCEPTS_PER_TURN]
                .read(&mut [0_u8; 1])
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock,
            "a connection past the bound was closed in the same turn"
        );

        let answer =
            accept_wayland_connections(&listener, "test", &mut accepting, |_| admitted += 1);
        assert_eq!((answer, admitted), (AcceptTurn::Drained, 0));
        for client in &mut clients[MAX_ACCEPTS_PER_TURN..] {
            assert_eq!(client.read(&mut [0_u8; 1]).unwrap(), 0);
        }
        assert!(accepting.spare.is_some(), "the spare was not opened again");
        drop(held);
    }

    #[test]
    fn a_listener_with_no_spare_stops_watching_a_full_table() {
        let directory = tempfile::tempdir().unwrap();
        let (listener, _client) = waiting_listener(directory.path());
        let mut accepting = WaylandAccepting::empty();
        let _held = fill_descriptors();
        let answer = accept_wayland_connections(&listener, "test", &mut accepting, |_| {
            panic!("a connection was accepted with the table full")
        });
        assert_eq!(answer, AcceptTurn::NoSpare);
    }

    /// epoll watches no ordinary file, so libwayland refuses one as a
    /// connection. Whether the file was closed is asked of the kernel, which
    /// reports the end of the one open file description wherever it ends.
    #[test]
    fn a_connection_libwayland_refuses_is_closed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("no-connection");
        seeddesk_atomic_file::write(&path, b"").unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        // SAFETY: plain system calls; the descriptor is owned at once.
        let watch: OwnedFd = unsafe {
            let watch = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            assert!(watch >= 0, "{}", io::Error::last_os_error());
            std::os::fd::FromRawFd::from_raw_fd(watch)
        };
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a live descriptor and a terminated path.
        let watched = unsafe {
            libc::inotify_add_watch(watch.as_raw_fd(), name.as_ptr(), libc::IN_CLOSE_WRITE)
        };
        assert!(watched >= 0, "{}", io::Error::last_os_error());

        let display = Display::<()>::new().unwrap();
        let error = display
            .handle()
            .insert_client(
                UnixStream::from(OwnedFd::from(file)),
                Arc::new(ClientState::default()),
            )
            .expect_err("libwayland took an ordinary file for a connection");
        assert_eq!(error.raw_os_error(), Some(libc::EPERM), "{error}");
        let mut events = [0_u8; 256];
        let read = File::from(watch).read(&mut events);
        assert!(
            matches!(read, Ok(length) if length > 0),
            "the refused descriptor was left open: {read:?}"
        );
    }
}
