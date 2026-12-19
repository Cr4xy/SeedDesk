use super::*;
use crate::desktop_protocol::NetworkCapability;

/// A fast account program may call before its asynchronous start completion
/// commits the kernel launch root. Retain that transport until the starts
/// already pending at admission finish; later launches never extend the wait.
pub(super) struct StartupServiceCall {
    call: IncomingServiceCall,
    waiting_for: Vec<RegistrationToken>,
    processes: Vec<seeddesk_wait::Process>,
}

/// Owns at most one supervised PAM transaction per credential with independent admission floors, so
/// a failed fingerprint check never delays password entry or vice versa. Within each credential,
/// checks stay serialized and each rejection doubles its wait.
pub(super) struct SessionAuthentication {
    pub(super) sender: channel::Sender<FinishedAuthentication>,
    pub(super) slots: [CredentialSlot; 3],
    pub(super) next_token: u64,
    pub(super) check: CredentialCheck,
}

#[derive(Default)]
pub(super) struct CredentialSlot {
    pub(super) active: Option<ActiveAuthentication>,
    pub(super) rejections: u32,
    pub(super) ready_at: Option<Instant>,
}

impl SessionAuthentication {
    pub(super) fn new(
        sender: channel::Sender<FinishedAuthentication>,
        check: CredentialCheck,
    ) -> Self {
        Self {
            sender,
            slots: Default::default(),
            next_token: 0,
            check,
        }
    }

    pub(super) fn slot(&self, credential: SessionCredential) -> &CredentialSlot {
        &self.slots[credential.index()]
    }

    pub(super) fn slot_mut(&mut self, credential: SessionCredential) -> &mut CredentialSlot {
        &mut self.slots[credential.index()]
    }

    #[cfg(test)]
    pub(super) fn password(&self) -> &CredentialSlot {
        self.slot(SessionCredential::Password)
    }

    /// The credential whose running transaction the generation calls
    /// `attempt`. Attempts are unique across credentials, so a response or a
    /// cancellation needs nothing else to find its transaction.
    pub(super) fn credential_of(&self, attempt: u64) -> Option<SessionCredential> {
        SessionCredential::ALL.into_iter().find(|credential| {
            self.slot(*credential)
                .active
                .as_ref()
                .is_some_and(|active| active.attempt == attempt)
        })
    }
}

/// Backend for lock-screen credential checks: live sessions only unlock via PAM in the supervisor's
/// isolated helper. The test-only Scripted variant uses the same prompt-and-respond exchange
/// against a harness-chosen passphrase.
pub(super) enum CredentialCheck {
    Pam,
    #[cfg(test)]
    Scripted {
        passphrase: String,
        password: super::headless::credentials::ScriptedPassword,
        devices: super::headless::credentials::ScriptedDevices,
    },
}

impl CredentialCheck {
    /// Makes this process's memory unreadable to anything a check could leak
    /// a secret to. A scripted check handles no real secret.
    pub(super) fn protect_process(&self) -> io::Result<()> {
        match self {
            Self::Pam => authentication::protect_process_credentials(),
            #[cfg(test)]
            Self::Scripted { .. } => Ok(()),
        }
    }

    pub(super) fn start(
        &self,
        uid: u32,
        user: String,
        credential: SessionCredential,
        publish: impl FnMut(authentication::Update) -> bool + Send + 'static,
    ) -> io::Result<seeddesk_wait::Sender<authentication::Control>> {
        match self {
            Self::Pam => authentication::start(
                uid,
                user,
                u8::try_from(compositor_vt()).map_err(io::Error::other)?,
                credential,
                publish,
            ),
            #[cfg(test)]
            Self::Scripted {
                passphrase,
                password,
                devices,
            } => super::headless::credentials::start(
                passphrase.clone(),
                password.clone(),
                devices.clone(),
                credential,
                publish,
            ),
        }
    }
}
pub(super) struct ActiveAuthentication {
    pub(super) attempt: u64,
    pub(super) token: u64,
    pub(super) controls: Option<seeddesk_wait::Sender<authentication::Control>>,
    /// The serial of the standing interactive prompt (`Masked` or `Visible`)
    /// awaiting a person's answer, if any. Informational and error messages
    /// are acknowledged automatically and are not tracked here.
    pub(super) pending_question: Option<u64>,
    /// Whether an answer to at least one interactive prompt has already been
    /// forwarded to the helper in this transaction.
    pub(super) answered: bool,
    pub(super) cancelled: bool,
}

impl ActiveAuthentication {
    /// Whether cancelling this transaction still counts as a refused password
    /// attempt: its answer was already forwarded to the password helper, so
    /// withdrawing it before completion cannot avoid the escalating retry delay.
    pub(super) fn counts_as_refusal(&self, credential: SessionCredential) -> bool {
        self.cancelled && credential == SessionCredential::Password && self.answered
    }
}
pub(super) struct FinishedAuthentication {
    pub(super) credential: SessionCredential,
    pub(super) attempt: u64,
    pub(super) token: Option<u64>,
    pub(super) update: authentication::Update,
}

/// Clipboard read result routed back through the event loop. Even immediate broker-decided outcomes
/// travel this channel to avoid re-entering the round trip that requested the read.
pub(super) struct FinishedClipboardRead {
    pub(super) request: u64,
    pub(super) content: Option<ClipboardText>,
}

/// Minimum cooldown between finished credential checks: even 0 rejections keep
/// MIN_AUTHENTICATION_INTERVAL so a runaway desktop loop cannot continuously spawn PAM helpers.
/// Each consecutive rejection doubles the wait up to the cap to block guessing without locking out
/// typos.
pub(super) fn session_authentication_cooldown(rejections: u32) -> Duration {
    if rejections == 0 {
        return MIN_AUTHENTICATION_INTERVAL;
    }
    let doubling = 1u64 << rejections.saturating_sub(1).min(16);
    Duration::from_secs(doubling).min(MAX_AUTHENTICATION_COOLDOWN)
}

pub(super) fn micros_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// The name one outcome goes by in the journal. Deliberately the variant
/// alone: how long a wait was and which account was asked about are either
/// uninteresting or nobody's business.
pub(super) const fn session_authentication_outcome_name(
    outcome: AuthenticationOutcome,
) -> &'static str {
    match outcome {
        AuthenticationOutcome::Accepted => "accepted",
        AuthenticationOutcome::Rejected { .. } => "rejected",
        AuthenticationOutcome::Deferred { .. } => "deferred",
        AuthenticationOutcome::Faulted { fault } => match fault {
            CredentialFault::SecretTooLong => "secret_too_long",
            CredentialFault::Unreadable => "unreadable",
            CredentialFault::HelperFailed => "helper_failed",
            CredentialFault::AccountRefused => "account_refused",
            CredentialFault::TokenExpired => "token_expired",
            CredentialFault::AttemptsExceeded => "attempts_exceeded",
            CredentialFault::Cancelled => "cancelled",
            CredentialFault::TimedOut => "timed_out",
        },
    }
}

/// How frequently one untrusted connection may report inhibitor changes to
/// the compositor. The reader coalesces every count received during this
/// interval, so a noisy private bus blocks only its own helper thread.
const IDLE_INHIBITOR_NOTIFICATION_INTERVAL: Duration = Duration::from_millis(50);
/// How long a helper that connected may take to introduce itself, and how
/// long the broker's loop may take to answer its admission or an update.
const IDLE_INHIBITOR_ADMISSION_TIMEOUT: Duration = Duration::from_secs(5);
/// A helper that connected to the idle-inhibitor socket sending its
/// introduction. The socket's own read timeout only ends one wait early.
const IDLE_INHIBITOR_INTRODUCTION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.idle_inhibitor_introduction");
/// The broker's loop answering an idle-inhibitor admission or count update.
/// The channel's own timeout only ends one wait early.
const IDLE_INHIBITOR_ANSWER: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.idle_inhibitor_answer");
/// Global cap (2 per app for the two activatable well-known names) so direct same-UID connections
/// cannot spawn unbounded threads. Kernel peer credentials still attribute each connection to a
/// launch.
pub(super) const MAX_IDLE_INHIBITOR_CONNECTIONS: usize = MAX_APPLICATIONS * 2;
/// Allows at most 2 connections per launch (portal and ScreenSaver activation). Enforced after
/// kernel/process-tree auth so a noisy launch cannot exhaust other apps' global connection
/// allowance.
pub(super) const MAX_IDLE_INHIBITOR_CONNECTIONS_PER_LAUNCH: usize = 2;

#[derive(Debug)]
enum ApplicationIdleInhibitorMessage {
    Opened {
        connection: u64,
        pid: u32,
        start_ticks: u64,
        count: u8,
        response: mpsc::SyncSender<bool>,
    },
    Changed {
        connection: u64,
        count: u8,
        response: mpsc::SyncSender<bool>,
    },
    Closed {
        connection: u64,
    },
}

pub(super) struct IdleInhibitorConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl Drop for IdleInhibitorConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn acquire_idle_inhibitor_connection(
    active: &Arc<AtomicUsize>,
) -> Option<IdleInhibitorConnectionPermit> {
    active
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < MAX_IDLE_INHIBITOR_CONNECTIONS).then_some(count + 1)
        })
        .ok()
        .map(|_| IdleInhibitorConnectionPermit {
            active: Arc::clone(active),
        })
}

pub(super) fn insert_application_idle_inhibitor_source(
    event_loop: &mut EventLoop<'static, Runtime>,
    socket_path: &Path,
    session_uid: u32,
) -> Result<()> {
    let listener = crate::unix_socket::bind_fresh(socket_path).with_context(|| {
        format!(
            "bind application idle-inhibitor socket {}",
            socket_path.display()
        )
    })?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "restrict application idle-inhibitor socket {}",
            socket_path.display()
        )
    })?;
    crate::broker_credentials::assign_socket_owner(socket_path, session_uid).with_context(
        || {
            format!(
                "assign application idle-inhibitor socket {} to the desktop user",
                socket_path.display()
            )
        },
    )?;

    let (sender, source) = channel::channel::<ApplicationIdleInhibitorMessage>();
    event_loop
        .handle()
        .insert_source(source, |event, _, runtime| match event {
            ChannelEvent::Msg(message) => {
                runtime.note_application_idle_inhibitor_message(message);
            }
            ChannelEvent::Closed => warn!(
                event = "idle_inhibitor_channel_closed",
                "application idle-inhibitor updates are no longer available"
            ),
        })
        .map_err(|error| anyhow!("insert idle-inhibitor update channel: {error}"))?;
    thread::Builder::new()
        .name("seeddesk-idle-inhibit".to_owned())
        .spawn(move || application_idle_inhibitor_server(listener, session_uid, sender))
        .context("start application idle-inhibitor listener")?;
    info!(
        event = "application_idle_inhibitor_service_ready",
        uid = session_uid
    );
    Ok(())
}

fn application_idle_inhibitor_server(
    listener: UnixListener,
    session_uid: u32,
    sender: channel::Sender<ApplicationIdleInhibitorMessage>,
) {
    let active = Arc::new(AtomicUsize::new(0));
    let next_connection = AtomicU64::new(1);
    let mut refusals = AcceptRefusals::new();
    loop {
        match accept_on_listener_thread(&mut refusals, || listener.accept(), None) {
            Accepted::Connection {
                value: (stream, _), ..
            } => {
                let Some(permit) = acquire_idle_inhibitor_connection(&active) else {
                    warn!(
                        event = "idle_inhibitor_connection_limit",
                        limit = MAX_IDLE_INHIBITOR_CONNECTIONS,
                        "dropping excess idle-inhibitor connection"
                    );
                    continue;
                };
                let connection = next_connection.fetch_add(1, Ordering::Relaxed).max(1);
                let connection_sender = sender.clone();
                if let Err(error) = thread::Builder::new()
                    .name("seeddesk-idle-client".to_owned())
                    .spawn(move || {
                        let _permit = permit;
                        let result = handle_idle_inhibitor_connection(
                            stream,
                            session_uid,
                            connection,
                            &connection_sender,
                        );
                        let _ = connection_sender
                            .send(ApplicationIdleInhibitorMessage::Closed { connection });
                        if let Err(error) = result {
                            warn!(event = "idle_inhibitor_connection_rejected", %error);
                        }
                    })
                {
                    warn!(event = "idle_inhibitor_worker_start_failed", %error);
                }
            }
            Accepted::Paused { .. } => {}
            Accepted::Failed(error) => {
                error!(event = "application_idle_inhibitor_accept_failed", %error);
                seeddesk_wait::descriptor_limit::pause(None);
            }
        }
    }
}

fn handle_idle_inhibitor_connection(
    mut stream: UnixStream,
    session_uid: u32,
    connection: u64,
    sender: &channel::Sender<ApplicationIdleInhibitorMessage>,
) -> Result<()> {
    let credentials =
        unix_peer_credentials(&stream).context("read idle-inhibitor connection credentials")?;
    if credentials.uid != session_uid {
        bail!(
            "idle-inhibitor peer UID {} is not the desktop UID {session_uid}",
            credentials.uid
        );
    }
    let pid = u32::try_from(credentials.pid)
        .ok()
        .filter(|pid| *pid != 0)
        .context("idle-inhibitor peer has no valid process id")?;
    let start_ticks =
        process_start_ticks(pid).context("read idle-inhibitor peer process start time")?;
    let mut introduction = [0_u8; 2];
    crate::unix_socket::Watched::new(
        &stream,
        IDLE_INHIBITOR_INTRODUCTION,
        Some(IDLE_INHIBITOR_ADMISSION_TIMEOUT),
        None,
    )
    .context("bound the idle-inhibitor connection introduction")?
    .read_exact(&mut introduction)
    .context("read idle-inhibitor connection introduction")?;
    if introduction[0] != IDLE_INHIBITOR_WIRE_VERSION {
        bail!(
            "idle-inhibitor peer uses unsupported protocol version {}",
            introduction[0]
        );
    }
    validate_idle_inhibitor_wire_count(introduction[1])?;
    let (response, admitted) = mpsc::sync_channel(1);
    sender
        .send(ApplicationIdleInhibitorMessage::Opened {
            connection,
            pid,
            start_ticks,
            count: introduction[1],
            response,
        })
        .map_err(|_| anyhow!("idle-inhibitor update channel ended"))?;
    let accepted = match idle_inhibitor_answer(&admitted) {
        Ok(accepted) => accepted,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            bail!("idle-inhibitor admission was not answered in time")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            bail!("idle-inhibitor admission ended without an answer")
        }
    };
    stream
        .write_all(&[u8::from(accepted)])
        .context("answer idle-inhibitor connection admission")?;
    if !accepted {
        bail!("idle-inhibitor peer is not an admitted application service");
    }
    stream
        .set_read_timeout(None)
        .context("make the established idle-inhibitor connection persistent")?;

    let mut buffer = [0_u8; 256];
    let mut last_sent = crate::clock::behaviour()
        .checked_sub(IDLE_INHIBITOR_NOTIFICATION_INTERVAL)
        .unwrap_or_else(crate::clock::behaviour);
    loop {
        let read = stream
            .read(&mut buffer)
            .context("read an idle-inhibitor count")?;
        if read == 0 {
            return Ok(());
        }
        for count in &buffer[..read] {
            validate_idle_inhibitor_wire_count(*count)?;
        }
        let mut newest = buffer[read - 1];
        if let Some(wait) = IDLE_INHIBITOR_NOTIFICATION_INTERVAL
            .checked_sub(crate::clock::behaviour_since(last_sent))
        {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a chattering program's counts are coalesced for the
            // rest of its notification interval, which only time ends; it
            // decides nothing, because the newest count is always published
            thread::sleep(wait);
        }

        // Drain everything the application queued during the throttle window
        // and publish only its newest state. A chatter cannot build a backlog
        // whose stale transitions occupy the compositor later.
        stream
            .set_nonblocking(true)
            .context("make idle-inhibitor count draining nonblocking")?;
        let mut disconnected = false;
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => {
                    disconnected = true;
                    break;
                }
                Ok(read) => {
                    for count in &buffer[..read] {
                        validate_idle_inhibitor_wire_count(*count)?;
                    }
                    newest = buffer[read - 1];
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("drain idle-inhibitor counts"),
            }
        }
        stream
            .set_nonblocking(false)
            .context("restore blocking idle-inhibitor reads")?;
        let (response, applied) = mpsc::sync_channel(1);
        sender
            .send(ApplicationIdleInhibitorMessage::Changed {
                connection,
                count: newest,
                response,
            })
            .map_err(|_| anyhow!("idle-inhibitor update channel ended"))?;
        let accepted = match idle_inhibitor_answer(&applied) {
            Ok(accepted) => accepted,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                bail!("idle-inhibitor update was not answered in time")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bail!("idle-inhibitor update ended without an answer")
            }
        };
        stream
            .write_all(&[u8::from(accepted)])
            .context("answer an idle-inhibitor count update")?;
        if !accepted {
            bail!("idle-inhibitor update came from an unadmitted connection");
        }
        last_sent = crate::clock::behaviour();
        if disconnected {
            return Ok(());
        }
    }
}

/// Waits up to IDLE_INHIBITOR_ADMISSION_TIMEOUT on its watchdog (or until loop exit) for an
/// idle-inhibitor admission/update answer. The watchdog never fires under the test harness so slow
/// loops on starved machines are waited for.
fn idle_inhibitor_answer(answer: &mpsc::Receiver<bool>) -> Result<bool, mpsc::RecvTimeoutError> {
    let deadline = IDLE_INHIBITOR_ANSWER.deadline(IDLE_INHIBITOR_ADMISSION_TIMEOUT);
    loop {
        match answer.recv_timeout(IDLE_INHIBITOR_ANSWER.remaining(deadline)) {
            Err(mpsc::RecvTimeoutError::Timeout) if !IDLE_INHIBITOR_ANSWER.expired(deadline) => {}
            answered => return answered,
        }
    }
}

fn validate_idle_inhibitor_wire_count(count: u8) -> Result<()> {
    if u32::from(count) > MAX_IDLE_INHIBITORS_PER_APPLICATION {
        bail!("idle-inhibitor count {count} exceeds the protocol limit");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApplicationIdleInhibitorConnection {
    pub(super) application_id: String,
    pub(super) launch_pid: u32,
    pub(super) count: u8,
}

pub(super) fn application_launch_may_open_idle_inhibitor_connection(
    connections: &BTreeMap<u64, ApplicationIdleInhibitorConnection>,
    launch_pid: u32,
) -> bool {
    connections
        .values()
        .filter(|active| active.launch_pid == launch_pid)
        .count()
        < MAX_IDLE_INHIBITOR_CONNECTIONS_PER_LAUNCH
}

const MAX_PENDING_SESSION_CONTROL_NOTIFICATIONS: usize = 64;

struct SessionControlNotificationPermit {
    pending: Arc<AtomicUsize>,
}

impl Drop for SessionControlNotificationPermit {
    fn drop(&mut self) {
        self.pending.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct SessionControlNotification {
    pid: u32,
    _permit: SessionControlNotificationPermit,
}

fn acquire_session_control_notification(
    pending: &Arc<AtomicUsize>,
) -> Option<SessionControlNotificationPermit> {
    pending
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < MAX_PENDING_SESSION_CONTROL_NOTIFICATIONS).then_some(count + 1)
        })
        .ok()
        .map(|_| SessionControlNotificationPermit {
            pending: Arc::clone(pending),
        })
}

/// Publishes the content-free notification socket for private-bus services after bounded-record
/// updates; the connection itself is the signal, and the kernel peer PID is resolved to a tracked
/// launch before reading any record.
pub(super) fn insert_application_session_control_source(
    event_loop: &mut EventLoop<'static, Runtime>,
    session_uid: u32,
) -> Result<PathBuf> {
    let path = service_runtime_directory()?.join(session_control::NOTIFY_SOCKET_NAME);
    insert_application_session_control_source_at(event_loop, session_uid, path)
}

/// The same endpoint at `path`: the service runtime directory's for a live
/// session, the session directory's for a headless one.
pub(super) fn insert_application_session_control_source_at(
    event_loop: &mut EventLoop<'static, Runtime>,
    session_uid: u32,
    path: PathBuf,
) -> Result<PathBuf> {
    let listener = crate::unix_socket::bind_fresh(&path)
        .context("bind application session-control notification socket")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .context("restrict application session-control notification socket")?;
    crate::broker_credentials::assign_socket_owner(&path, session_uid)
        .context("assign application session-control notification socket to the desktop user")?;

    let (sender, source) = channel::channel::<SessionControlNotification>();
    event_loop
        .handle()
        .insert_source(source, |event, _, runtime| match event {
            ChannelEvent::Msg(notification) => {
                if runtime.refresh_application_session_control_for_process(notification.pid) {
                    runtime.dispatch_desktop_event(DesktopEvent::ApplicationSessionControlChanged);
                }
            }
            ChannelEvent::Closed => warn!(
                event = "application_session_control_channel_closed",
                "private application session-control notifications are no longer available"
            ),
        })
        .map_err(|error| anyhow!("insert application session-control channel: {error}"))?;
    thread::Builder::new()
        .name("seeddesk-session-control".to_owned())
        .spawn(move || serve_application_session_control(&listener, &sender))
        .context("start application session-control notification listener")?;
    info!(
        event = "application_session_control_ready",
        uid = session_uid
    );
    Ok(path)
}

/// Hands every notification made on `listener` to the broker's loop until it
/// can no longer accept: only an error other than a full descriptor table
/// ends it.
pub(super) fn serve_application_session_control(
    listener: &UnixListener,
    sender: &channel::Sender<SessionControlNotification>,
) {
    let pending = Arc::new(AtomicUsize::new(0));
    let mut refusals = AcceptRefusals::new();
    loop {
        match accept_on_listener_thread(&mut refusals, || listener.accept(), None) {
            Accepted::Connection {
                value: (stream, _), ..
            } => {
                let Some(permit) = acquire_session_control_notification(&pending) else {
                    warn!(
                        event = "application_session_control_notification_limit",
                        limit = MAX_PENDING_SESSION_CONTROL_NOTIFICATIONS
                    );
                    continue;
                };
                match unix_peer_pid(&stream) {
                    Ok(pid) => {
                        let _ = sender.send(SessionControlNotification {
                            pid,
                            _permit: permit,
                        });
                    }
                    Err(error) => warn!(
                        event = "application_session_control_peer_rejected",
                        %error
                    ),
                }
            }
            Accepted::Paused { .. } => {}
            Accepted::Failed(error) => {
                error!(event = "application_session_control_accept_failed", %error);
                break;
            }
        }
    }
}

impl Runtime {
    pub(in crate::compositor) fn observed_window_connection(
        &self,
        window: &WindowRecord,
    ) -> Option<(DesktopApplicationInstance, String)> {
        // The window record preserves the immutable launch identity from adoption across client
        // socket close and launch-root process exit; live lookups below handle windows without one.
        if let (Some(instance), Some(application)) =
            (window.application_instance, window.application.as_deref())
        {
            if application != UNNAMED_APPLICATION {
                return Some((instance, application.to_owned()));
            }
        }
        if let Some(xwm) = window.shell.xwm_id() {
            return self.wayland.xwayland_launch_identity(xwm);
        }
        let surface = window.shell.surface()?;
        let client = self.wayland.display_handle.get_client(surface.id()).ok()?;
        let identity = client.get_data::<ClientState>()?.application.as_ref()?;
        Some((identity.instance, identity.application_id.clone()))
    }

    pub(super) fn observed_window_client_process(
        &self,
        window: &WindowRecord,
    ) -> Option<ObservedProcess> {
        // X11 client sockets belong to Xwayland, not the window's owner process.
        if window.shell.xwm_id().is_some() {
            return None;
        }
        let surface = window.shell.surface()?;
        let client = self.wayland.display_handle.get_client(surface.id()).ok()?;
        client.get_data::<ClientState>()?.observed_peer_process()
    }

    /// Bounded, content-free desktop snapshot for trusted operational tooling; intentionally
    /// excludes client titles, client-declared app IDs, menu labels, scene contents, and generation
    /// state.
    pub(super) fn desktop_observation(&self) -> DesktopObservation {
        let mut launches = BTreeMap::<u64, ObservedLaunch>::new();
        for child in self
            .application_children
            .iter()
            .filter(|child| child.half == ApplicationHalf::Window)
        {
            let DesktopApplicationInstance::Launch { serial } = child.instance else {
                continue;
            };
            let pid = child.child.id();
            launches.insert(
                serial,
                ObservedLaunch {
                    serial,
                    application_id: child.application_id.clone(),
                    process: process_start_ticks(pid)
                        .ok()
                        .map(|start_ticks| ObservedProcess { pid, start_ticks }),
                },
            );
        }

        let live_windows = self
            .wayland
            .windows
            .iter()
            .filter(|window| window.shell.alive())
            .collect::<Vec<_>>();
        let windows_total = live_windows.len();
        for window in &live_windows {
            let Some((DesktopApplicationInstance::Launch { serial }, application_id)) =
                self.observed_window_connection(window)
            else {
                continue;
            };
            launches.entry(serial).or_insert_with(|| ObservedLaunch {
                serial,
                application_id,
                // Omit process once child record exits; the old numeric PID may have been reused.
                process: None,
            });
        }
        let mut windows = Vec::with_capacity(windows_total.min(MAX_OBSERVED_WINDOWS));
        for window in live_windows.into_iter().take(MAX_OBSERVED_WINDOWS) {
            let launch_serial =
                self.observed_window_connection(window)
                    .and_then(|(instance, _application_id)| {
                        let DesktopApplicationInstance::Launch { serial } = instance else {
                            return None;
                        };
                        Some(serial)
                    });
            windows.push(ObservedWindow {
                id: window.id,
                // The broker's plain-language placeholder is useful in UI,
                // but it is not an immutable application identity. Absence is
                // the truthful machine-readable answer for an untracked peer.
                application_id: window
                    .application
                    .as_deref()
                    .filter(|application| *application != UNNAMED_APPLICATION)
                    .map(str::to_owned),
                launch_serial,
                client_process: self.observed_window_client_process(window),
                mapped: window.mapped,
                shown: window.presentation.shown,
                focused: self.wayland.focused_window == Some(window.id),
                geometry: window.rectangle,
                output: output_for_window_index(window.rectangle, &self.wayland.desktop_outputs)
                    .and_then(|index| u32::try_from(index).ok()),
                maximized: window.presentation.maximized,
                fullscreen: window.presentation.fullscreen,
            });
        }

        let launches_total = launches.len();
        let rendering = self
            .sorted_surface_keys()
            .into_iter()
            .filter_map(|key| self.surface(key))
            .map(|surface| (surface.output.name(), surface.frame_observation.observe()))
            .collect::<BTreeMap<_, _>>();
        DesktopObservation {
            schema: DESKTOP_OBSERVATION_SCHEMA,
            sequence: self.wayland.state_revision,
            scene_revision: Some(self.wayland.desktop_scene_revision),
            session_id: self.run_id.clone(),
            broker_build_id: crate::build_id().to_owned(),
            desktop_build_id: self.wayland.desktop.manifest.build_id.clone(),
            input: self.input_consumption.observation(),
            launches_total,
            launches_complete: launches_total <= MAX_OBSERVED_LAUNCHES,
            windows_total,
            windows_complete: windows_total <= MAX_OBSERVED_WINDOWS,
            outputs: self
                .wayland
                .desktop_outputs
                .iter()
                .copied()
                .zip(&self.wayland.desktop_displays)
                .enumerate()
                .filter_map(|(index, (geometry, display))| {
                    Some(ObservedOutput {
                        index: u32::try_from(index).ok()?,
                        name: display.name.clone(),
                        geometry,
                        scale_percent: display.scale_percent,
                        primary: display.primary,
                        rendering: rendering.get(&display.name).cloned(),
                    })
                })
                .collect(),
            launches: launches.into_values().take(MAX_OBSERVED_LAUNCHES).collect(),
            windows,
        }
    }

    /// Delivers native idle-inhibitor visibility/lifetime changes after state application (e.g.
    /// lock-curtain toggles), avoiding generation re-entrancy while adopting a response. Only
    /// dispatches a round trip when the active inhibitor set changes, not on every video frame
    /// commit.
    pub(super) fn forward_native_idle_inhibitor_change(&mut self) {
        let before = self.wayland.idle_inhibiting_surfaces.len();
        self.wayland
            .idle_inhibiting_surfaces
            .retain(|inhibitor| inhibitor.surface.alive());
        let removed = self.wayland.idle_inhibiting_surfaces.len() != before;
        self.wayland.idle_inhibitors_changed |= removed;
        if self.desktop_restored && std::mem::take(&mut self.wayland.idle_inhibitors_changed) {
            let inhibitors = self.wayland.idle_inhibitors();
            if self.wayland.announced_idle_inhibitors.as_ref() != Some(&inhibitors) {
                self.announce_idle_inhibitors(inhibitors);
            }
        }
    }

    fn announce_idle_inhibitors(&mut self, inhibitors: Vec<ApplicationIdleInhibitor>) {
        self.wayland.announced_idle_inhibitors = Some(inhibitors);
        self.dispatch_desktop_event(DesktopEvent::IdleInhibitorsChanged);
    }

    /// Notifies the generation of a pointer cursor change not already carried by a round-trip
    /// snapshot, such as a client changing the cursor under a stationary pointer or the seat
    /// resetting it when crossing out of that client.
    pub(super) fn forward_pointer_cursor_change(&mut self) {
        if self.desktop_restored && std::mem::take(&mut self.wayland.pointer_cursor_changed) {
            self.dispatch_desktop_event(DesktopEvent::PointerCursorChanged);
        }
    }

    fn note_application_idle_inhibitor_message(
        &mut self,
        message: ApplicationIdleInhibitorMessage,
    ) {
        let mut reply = None;
        let changed = match message {
            ApplicationIdleInhibitorMessage::Opened {
                connection,
                pid,
                start_ticks,
                count,
                response: admission_response,
            } => {
                let mut admitted = false;
                if process_start_ticks(pid).ok() == Some(start_ticks)
                    && !self
                        .application_idle_inhibitor_connections
                        .contains_key(&connection)
                {
                    if let Some(identity) = self.application_identity_for_process(pid) {
                        admitted = application_launch_may_open_idle_inhibitor_connection(
                            &self.application_idle_inhibitor_connections,
                            identity.launch_pid,
                        );
                        if admitted {
                            self.application_idle_inhibitor_connections.insert(
                                connection,
                                ApplicationIdleInhibitorConnection {
                                    application_id: identity.application_id,
                                    launch_pid: identity.launch_pid,
                                    count,
                                },
                            );
                        }
                    }
                }
                reply = Some((admission_response, admitted));
                admitted
            }
            ApplicationIdleInhibitorMessage::Changed {
                connection,
                count,
                response: update_response,
            } => {
                if let Some(active) = self
                    .application_idle_inhibitor_connections
                    .get_mut(&connection)
                {
                    let changed = active.count != count;
                    active.count = count;
                    reply = Some((update_response, true));
                    changed
                } else {
                    reply = Some((update_response, false));
                    false
                }
            }
            ApplicationIdleInhibitorMessage::Closed { connection } => self
                .application_idle_inhibitor_connections
                .remove(&connection)
                .is_some(),
        };
        if changed {
            self.refresh_application_idle_inhibitors(true);
        }
        if let Some((response, accepted)) = reply {
            let _ = response.send(accepted);
        }
    }

    /// Reconciles live helper connections against broker-launched process trees: kernel peer creds
    /// set trusted identity, process start time closes admission PID-reuse races, EOF cleans up
    /// helpers, and launch exit is independent.
    pub(super) fn refresh_application_idle_inhibitors(&mut self, notify_generation: bool) {
        let before = self.wayland.idle_inhibitors();
        let inhibitors = self
            .application_idle_inhibitor_connections
            .values()
            .filter(|connection| connection.count > 0)
            .fold(BTreeMap::<String, u32>::new(), |mut counts, connection| {
                let count = counts.entry(connection.application_id.clone()).or_default();
                *count = count
                    .saturating_add(u32::from(connection.count))
                    .min(MAX_IDLE_INHIBITORS_PER_APPLICATION);
                counts
            })
            .into_iter()
            .map(|(application_id, count)| ApplicationIdleInhibitor {
                application_id: Some(application_id),
                count,
            })
            .collect::<Vec<_>>();
        if let Err(error) = validate_idle_inhibitors(&inhibitors) {
            warn!(
                event = "application_idle_inhibitor_connections_rejected",
                %error,
                "ignoring an invalid bounded inhibitor account"
            );
            return;
        }
        self.wayland.dbus_idle_inhibitors = inhibitors;
        if notify_generation && self.desktop_restored {
            let inhibitors = self.wayland.idle_inhibitors();
            if before != inhibitors {
                self.announce_idle_inhibitors(inhibitors);
            }
        }
    }

    /// Resolves kernel-authenticated pid to a launch via direct ancestry or a process group whose
    /// leader descends from it (for bus-activated services). Wayland connections use their socket
    /// or application_identity_by_ancestry instead.
    pub(super) fn application_identity_for_process(
        &self,
        pid: u32,
    ) -> Option<ApplicationConnectionIdentity> {
        // Read direct and process-group ancestry once to avoid walking /proc per tracked launch
        // (apps * ancestry depth) on the compositor thread.
        let lineage = ProcessLaunchLineage::read(pid);
        self.application_children
            .iter()
            .rev()
            .find(|application| lineage.belongs_to(application.child.id()))
            .map(ApplicationChild::connection_identity)
    }

    /// The launch `instance` while the broker still tracks it: what a
    /// connection on that launch's own Wayland socket belongs to.
    pub(super) fn application_identity_for_launch(
        &self,
        instance: DesktopApplicationInstance,
    ) -> Option<ApplicationConnectionIdentity> {
        self.application_children
            .iter()
            .rev()
            .find(|application| application.instance == instance)
            .map(ApplicationChild::connection_identity)
    }

    /// Direct ancestry only; process groups are untrusted because any session process can join
    /// them.
    pub(super) fn application_identity_by_ancestry(
        &self,
        pid: u32,
    ) -> Option<ApplicationConnectionIdentity> {
        let ancestry = process_ancestry(pid);
        self.application_children
            .iter()
            .rev()
            .find(|application| ancestry.contains(&application.child.id()))
            .map(ApplicationChild::connection_identity)
    }

    /// Admit one bounded opaque application-service call after associating its
    /// kernel-authenticated peer with a launch the broker still owns.
    pub(super) fn accept_desktop_service_request(&mut self, call: IncomingServiceCall) {
        if !self.desktop_service_request_admissible() {
            desktop_service::shutdown_call(&call.connection);
            return;
        }
        if !self.startup_service_calls.is_empty()
            && self.pending_desktop_service_requests() + self.startup_service_calls.len()
                >= MAX_DESKTOP_SERVICE_REQUESTS
        {
            // Preserve ordinary admission at capacity, rather than adding a
            // queue-specific refusal or exceeding the existing transport bound.
            self.resume_startup_service_calls(true);
        }
        let unattributed = if call.active_desktop {
            call.peer_pid == self.wayland.desktop.pid()
                && call
                    .delegated_pid
                    .is_some_and(|pid| self.application_identity_for_process(pid).is_none())
        } else {
            self.application_identity_for_process(call.peer_pid)
                .is_none()
        };
        if unattributed && !self.pending_launch_completions.is_empty() {
            if self.pending_desktop_service_requests() + self.startup_service_calls.len()
                < MAX_DESKTOP_SERVICE_REQUESTS
            {
                let processes = std::iter::once(call.peer_pid)
                    .chain(call.delegated_pid)
                    .map(|pid| {
                        seeddesk_wait::Process::pin(pid).and_then(|process| {
                            process.ok_or_else(|| {
                                io::Error::new(io::ErrorKind::NotFound, "service caller ended")
                            })
                        })
                    })
                    .collect::<io::Result<Vec<_>>>();
                if let Ok(processes) = processes {
                    self.startup_service_calls.push(StartupServiceCall {
                        call,
                        waiting_for: self.pending_launch_completions.clone(),
                        processes,
                    });
                    return;
                }
            } else {
                // A full queue falls back to ordinary admission, including its
                // existing limit. Flush retained calls first to keep one bound
                // on all transports; no call is refused merely for queueing.
                self.resume_startup_service_calls(true);
            }
        }
        self.accept_desktop_service_request_now(call, true);
    }

    pub(super) fn resume_startup_service_calls(&mut self, flush: bool) {
        let pending = std::mem::take(&mut self.startup_service_calls);
        for retained in pending {
            if desktop_service::connection_closed(&retained.call.connection) {
                continue;
            }
            if !flush
                && retained
                    .waiting_for
                    .iter()
                    .any(|token| self.pending_launch_completions.contains(token))
            {
                self.startup_service_calls.push(retained);
                continue;
            }
            // Verify pinned process handles are still live before walking numeric PIDs to block
            // PID-reuse races.
            let live = retained
                .processes
                .iter()
                .all(|process| process.ended().is_ok_and(|ended| !ended));
            self.accept_desktop_service_request_now(retained.call, live);
        }
    }

    fn accept_desktop_service_request_now(&mut self, call: IncomingServiceCall, live: bool) {
        if !self.desktop_service_request_admissible() {
            desktop_service::shutdown_call(&call.connection);
            return;
        }
        if call.active_desktop && call.peer_pid != self.wayland.desktop.pid() {
            warn!(
                event = "desktop_service_request_refused",
                reason = "active_desktop_origin_mismatch"
            );
            desktop_service::shutdown_call(&call.connection);
            return;
        }
        // Require the kernel-authenticated helper (private bus descendant) and delegated sender
        // process trees to match; prevents a process on another launch's bus from receiving a
        // stream if a picker falsely names the bus owner.
        let peer_identity = live
            .then(|| self.application_identity_for_process(call.peer_pid))
            .flatten();
        let delegated_identity = live
            .then(|| self.delegated_identity(call.delegated_pid, peer_identity.as_ref()))
            .flatten();
        // Preserve which launch's private bus carried the call before generic resolution drops it;
        // it is the sole remaining kernel-authenticated origin fact.
        let bus_application_id = if call.active_desktop {
            delegated_identity
                .as_ref()
                .map(|identity| identity.application_id.clone())
        } else {
            peer_identity
                .as_ref()
                .map(|identity| identity.application_id.clone())
        };
        // Capture the admitted processes now. By the time a person sees the
        // consent question, either may have exited; a later process lookup
        // cannot replace these authenticated facts or the launch scoping above.
        let mut delegated = call.delegated_pid.map(described_process);
        if let (Some(process), Some(identity)) = (delegated.as_mut(), delegated_identity.as_ref()) {
            self.describe_sandboxed_caller(process, identity);
        }
        let sandboxed = delegated_identity
            .as_ref()
            .and_then(|identity| self.sandboxed_application(identity));
        let verified = delegated
            .as_ref()
            .map(|process| verified_caller(process, sandboxed))
            .unwrap_or_default();
        let caller_network = verified.network;
        let origin = DesktopServiceOrigin {
            service_context: BTreeMap::new(),
            peer: described_process(call.peer_pid),
            installed_program: verified.installed_program,
            confined_application: verified.confined_application,
            delegated,
            bus_application_id: bus_application_id.clone(),
        };
        let identity = match if call.active_desktop {
            call.delegated_pid.map_or_else(
                || {
                    Ok(ApplicationConnectionIdentity {
                        application_id: UNNAMED_APPLICATION.to_owned(),
                        launch_pid: call.peer_pid,
                        instance: untracked_process_instance(call.peer_pid),
                        launch_context: 0,
                        clipboard_without_focus: false,
                        desktop_tools: false,
                    })
                },
                |delegated_pid| {
                    active_desktop_service_identity(
                        delegated_pid,
                        delegated_identity,
                        self.application_session.uid,
                    )
                },
            )
        } else {
            desktop_service_identity(
                call.peer_pid,
                call.delegated_pid,
                peer_identity,
                delegated_identity,
            )
        } {
            Ok(identity) => identity,
            Err(reason) => {
                warn!(event = "desktop_service_request_refused", reason);
                desktop_service::shutdown_call(&call.connection);
                return;
            }
        };
        // Registrations come from a launch's own helpers outside its sandbox,
        // never from a process inside one.
        if (call.register_principal_relay || call.register_launch_bus || call.thread_authority)
            && self
                .sandbox_app_id_for_instance(identity.instance)
                .is_some()
            && matches!(
                seeddesk_core::app_sandbox_launch::process_application_id(call.peer_pid),
                Ok(Some(_))
            )
        {
            warn!(
                event = "desktop_service_request_refused",
                reason = "registration_from_inside_sandbox",
                application_id = %identity.application_id
            );
            desktop_service::shutdown_call(&call.connection);
            return;
        }
        if call.register_principal_relay {
            let registered = match self.register_desktop_service_relay(&call, &identity, &origin) {
                Ok(_) => true,
                Err(error) => {
                    Self::log_registration_refused(&identity.application_id, "relay", &error);
                    false
                }
            };
            let _ = desktop_service::answer_call(
                &call.connection,
                if registered {
                    b"registered"
                } else {
                    b"unverified"
                },
            );
            return;
        }
        if call.register_launch_bus {
            self.register_application_bus(call, &identity, &origin);
            return;
        }
        if call.thread_authority {
            self.establish_thread_authority(call, &identity, &origin);
            return;
        }
        let Some(call) = self.intercept_cooperation_host_call(call) else {
            return;
        };
        if let Some(event) =
            self.admit_desktop_service_request(call, identity, origin, caller_network)
        {
            self.dispatch_desktop_event(event);
        }
    }

    /// Resolves the helper-named caller PID from its own process tree. Only the test headless
    /// harness falls back to the bus-carrying helper's launch when the test process itself calls a
    /// private bus; non-harness builds reject unattributed callers.
    pub(super) fn delegated_identity(
        &self,
        delegated_pid: Option<u32>,
        peer: Option<&ApplicationConnectionIdentity>,
    ) -> Option<ApplicationConnectionIdentity> {
        let pid = delegated_pid?;
        let identity = self.application_identity_for_process(pid);
        #[cfg(test)]
        let identity = identity.or_else(|| {
            self.application_session
                .harness
                .as_ref()?
                .bus_caller(pid, peer?)
        });
        #[cfg(not(test))]
        let _ = peer;
        identity
    }

    /// Test-only admission where the headless harness supplies the virtual launch identity because
    /// no test process belongs to a launch. Production builds never take this path and resolve
    /// every call via accept_desktop_service_request.
    #[cfg(test)]
    pub(super) fn accept_desktop_service_request_as(
        &mut self,
        call: IncomingServiceCall,
        identity: ApplicationConnectionIdentity,
    ) {
        if let Some(event) = self.admit_controlled_desktop_service_request_as(call, identity) {
            self.dispatch_desktop_event(event);
        }
    }

    /// The same admission, with the policy response controlled by a headless
    /// scenario. It returns the event a real generation would be handed, so
    /// tests can complete a generic call without inventing a feature protocol.
    #[cfg(test)]
    pub(super) fn admit_controlled_desktop_service_request_as(
        &mut self,
        call: IncomingServiceCall,
        identity: ApplicationConnectionIdentity,
    ) -> Option<DesktopEvent> {
        assert!(
            self.application_session.harness.is_some(),
            "only a headless session's harness names a caller"
        );
        if !self.desktop_service_request_admissible() {
            desktop_service::shutdown_call(&call.connection);
            return None;
        }
        // The harness supplies process association as a virtual input;
        // process description still comes from that actual kernel PID.
        let mut delegated = call.delegated_pid.map(described_process);
        if let Some(process) = delegated.as_mut() {
            self.describe_sandboxed_caller(process, &identity);
        }
        let verified = delegated
            .as_ref()
            .map(|process| verified_caller(process, self.sandboxed_application(&identity)))
            .unwrap_or_default();
        let caller_network = verified.network;
        let origin = DesktopServiceOrigin {
            service_context: BTreeMap::new(),
            peer: described_process(call.peer_pid),
            installed_program: verified.installed_program,
            confined_application: verified.confined_application,
            delegated,
            bus_application_id: Some(identity.application_id.clone()),
        };
        self.admit_desktop_service_request(call, identity, origin, caller_network)
    }

    pub(super) fn pending_desktop_service_requests(&self) -> usize {
        self.desktop_service_requests
            .iter()
            .filter(|call| {
                !call.transport_retired && call.lifetime == DesktopServiceLifetime::Pending
            })
            .count()
    }

    pub(super) fn active_desktop_service_subscriptions(&self) -> usize {
        self.desktop_service_requests
            .iter()
            .filter(|call| {
                !call.transport_retired && call.lifetime == DesktopServiceLifetime::Subscription
            })
            .count()
    }

    /// Whether a call can be taken at all: none while the session is not in
    /// front, and none beyond the bound on calls waiting for policy.
    fn desktop_service_request_admissible(&self) -> bool {
        if self.wayland.desktop_error.is_some() {
            debug!(
                event = "desktop_service_request_refused",
                reason = "generation_unavailable"
            );
            return false;
        }
        if self.input_suspended {
            // An activated portal can outlive the active VT; dropping the call here fails it
            // without reaching policy or drawing a picker behind (and later through) the inactive
            // desktop.
            debug!(
                event = "desktop_service_request_refused",
                reason = "session_inactive"
            );
            return false;
        }
        if self.pending_desktop_service_requests() >= MAX_DESKTOP_SERVICE_REQUESTS {
            warn!(
                event = "desktop_service_request_refused",
                reason = "limit",
                pending = self.pending_desktop_service_requests()
            );
            return false;
        }
        true
    }

    /// Forwards a resolved call to the generation and holds it until answered or the caller exits.
    /// The request's SeedDesk sandbox launch overrides caller_network read by verified_caller.
    fn admit_desktop_service_request(
        &mut self,
        call: IncomingServiceCall,
        identity: ApplicationConnectionIdentity,
        mut origin: DesktopServiceOrigin,
        caller_network: Option<NetworkCapability>,
    ) -> Option<DesktopEvent> {
        origin.service_context = self
            .application_children
            .iter()
            .find(|application| application.instance == identity.instance)
            .map(|application| application.service_context.clone())
            .unwrap_or_default();
        if identity.application_id == UNNAMED_APPLICATION {
            // UI consent text only states the desktop will not guess, so log the
            // kernel-authenticated peer/delegated executables and admitting bus launch here for
            // post-hoc debugging.
            warn!(
                event = "desktop_service_request_unnamed",
                peer_pid = origin.peer.pid,
                peer_program = %origin.peer.program,
                delegated_pid = origin.delegated.as_ref().map_or(0, |process| process.pid),
                delegated_program = origin
                    .delegated
                    .as_ref()
                    .map_or("-", |process| process.program.as_str()),
                bus_application_id = origin.bus_application_id.as_deref().unwrap_or("-")
            );
        }
        if call.body.len() > MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            // The wire reader already enforces this.  Keeping the check at the
            // trust boundary makes that property explicit if another bounded
            // transport is added later.
            warn!(
                event = "desktop_service_request_refused",
                reason = "body_limit",
                application_id = %identity.application_id
            );
            desktop_service::shutdown_call(&call.connection);
            return None;
        }
        let request = self.next_desktop_service_request.max(1);
        self.next_desktop_service_request = request.wrapping_add(1).max(1);
        if self
            .desktop_service_requests
            .iter()
            .any(|pending| pending.request == request)
        {
            error!(
                event = "desktop_service_request_refused",
                reason = "identifier_exhaustion"
            );
            desktop_service::shutdown_call(&call.connection);
            return None;
        }
        let authenticated = self.desktop_service_authentication(&call, &identity, &origin);
        // Sandboxed launches may only reach desktop services via their broker-verified portal relay
        // naming the caller: direct in-sandbox calls and unverified cross-process claims are
        // refused, while outside-sandbox helpers still ask for themselves.
        let inside = |pid: u32| {
            matches!(
                seeddesk_core::app_sandbox_launch::process_application_id(pid),
                Ok(Some(_))
            )
        };
        if !authenticated.authenticated_relay
            && self
                .sandbox_app_id_for_instance(identity.instance)
                .is_some()
            && (call.delegated_pid.is_some() || inside(call.peer_pid))
        {
            warn!(
                event = "desktop_service_request_refused",
                reason = "sandboxed_without_verified_relay",
                application_id = %identity.application_id
            );
            if let Some(descriptor) = call.descriptor.as_ref() {
                crate::socket_end::end_socket(descriptor);
            }
            desktop_service::shutdown_call(&call.connection);
            return None;
        }
        let subject = if authenticated.authenticated_relay {
            let pinned = call
                .delegated_process
                .context("the service caller was not identified")
                .and_then(service_sockets::ServiceSubject::pin);
            match pinned {
                Ok(subject) => Some(subject),
                Err(_) => {
                    // Authentication raced caller departure. No request or
                    // resource may reach policy, and every copy is ended.
                    if let Some(descriptor) = call.descriptor.as_ref() {
                        crate::socket_end::end_socket(descriptor);
                    }
                    desktop_service::shutdown_call(&call.connection);
                    debug!(
                        event = "desktop_service_request_refused",
                        reason = "authenticated_caller_ended"
                    );
                    return None;
                }
            }
        } else {
            None
        };
        let access = if authenticated.authenticated_relay
            && serde_json::from_slice::<serde_json::Value>(&call.body)
                .is_ok_and(|body| body["service"] == "desktop_access")
        {
            if call.descriptor.is_none()
                && serde_json::from_slice::<serde_json::Value>(&call.body).is_ok_and(|body| {
                    body["operation"] == "disconnect_domains" && body["version"] == 1
                })
            {
                if let Some(sandbox) = self
                    .application_children
                    .iter_mut()
                    .find(|child| child.instance == identity.instance)
                    .and_then(|child| child.sandbox.as_mut())
                {
                    sandbox.disconnect_domains(call.connection);
                }
                return None;
            }
            self.application_children
                .iter()
                .find(|child| child.instance == identity.instance)
                .and_then(|child| child.sandbox.as_ref())
                .map(|sandbox| DesktopServiceRequestSource::DesktopAccess {
                    inspect: sandbox.inspect_desktop,
                    control: sandbox.control_desktop,
                })
        } else {
            None
        };
        let confined_network = self.confined_network(identity.instance, caller_network);
        let descriptor = call.descriptor.is_some();
        let application_id = identity.application_id;
        let application_instance = identity.instance;
        let helper_process = DesktopApplicationInstance::Process {
            pid: origin.peer.pid,
            start_ticks: origin.peer.start_ticks,
        };
        let confined_caller = origin.confined_application.is_some();
        let ending_watch = service_sockets::LifetimeWatch::new(
            &self.loop_handle,
            &call.connection,
            helper_process,
            application_instance,
            subject.as_deref(),
        );
        self.desktop_service_requests
            .push(PendingDesktopServiceRequest {
                ending_watch,
                request,
                lifetime: DesktopServiceLifetime::Pending,
                subscription_needs_restore: false,
                application_id: application_id.clone(),
                application_instance,
                active_desktop: call.active_desktop,
                transport_retired: false,
                helper_process,
                confined_caller,
                subject,
                connection: crate::socket_end::EndOnDrop::new(call.connection),
                descriptor: call.descriptor.map(crate::socket_end::EndOnDrop::new),
            });
        info!(
            event = "desktop_service_request_received",
            request,
            application_id = %application_id,
            descriptor
        );
        Some(DesktopEvent::DesktopServiceRequest {
            request,
            source: if let Some(access) = access {
                access
            } else if call.active_desktop {
                DesktopServiceRequestSource::ActiveDesktop
            } else {
                DesktopServiceRequestSource::Application
            },
            confined_network: confined_network.map(Box::new),
            application_id,
            application_instance,
            principal: authenticated.principal,
            authenticated_relay: authenticated.authenticated_relay,
            authenticated_image: authenticated.authenticated_image.map(Box::new),
            origin,
            body: call.body,
            descriptor,
        })
    }

    /// Tells the generation that a call it was sent has ended. A call still
    /// waiting unsent is withdrawn instead: the generation hears of neither
    /// the call nor its end.
    fn end_desktop_service_request_for_generation(&mut self, request: u64) {
        if self.withdraw_unsent_desktop_service_request(request) {
            return;
        }
        self.dispatch_desktop_event(DesktopEvent::DesktopServiceRequestClosed { request });
    }

    /// Report calls whose helper disappeared while waiting for policy.  The
    /// descriptor is dropped before the event, so a cancelled request cannot
    /// be consumed by a late generation action.
    pub(super) fn maintain_desktop_service_requests(&mut self) {
        if self.wayland.desktop_error.is_some() {
            // Shut down caller sockets immediately, but keep ownership records so a recovered
            // generation can clean up migrated state.
            let requests = self
                .desktop_service_requests
                .iter_mut()
                .filter_map(|pending| {
                    if pending.transport_retired {
                        return None;
                    }
                    pending.transport_retired = true;
                    pending.subscription_needs_restore = false;
                    desktop_service::shutdown_call(&pending.connection);
                    pending.descriptor.take();
                    Some(pending.request)
                })
                .collect::<Vec<_>>();
            for request in requests {
                self.revoke_service_sockets_for_request(request);
                self.cancel_image_captures_for_request(request);
            }
            return;
        }
        let closed = self
            .desktop_service_requests
            .iter()
            .filter(|pending| {
                desktop_service::connection_closed(&pending.connection)
                    || !service_sockets::watched_live(
                        pending.ending_watch.as_ref(),
                        pending.helper_process,
                    )
                    || !service_sockets::watched_live(
                        pending.ending_watch.as_ref(),
                        pending.application_instance,
                    )
                    || pending
                        .subject
                        .as_ref()
                        .is_some_and(|subject| !subject.live())
            })
            .map(|pending| pending.request)
            .collect::<Vec<_>>();
        for request in closed {
            let Some(index) = self
                .desktop_service_requests
                .iter()
                .position(|pending| pending.request == request)
            else {
                continue;
            };
            let pending = self.desktop_service_requests.remove(index);
            desktop_service::shutdown_call(&pending.connection);
            self.revoke_service_sockets_for_request(request);
            self.cancel_image_captures_for_request(request);
            info!(
                event = "desktop_service_request_closed",
                request,
                application_id = %pending.application_id,
                subject_pid = pending.subject.as_ref().map(|subject| subject.birth().pid),
                subject_start_ticks = pending.subject.as_ref().map(|subject| subject.birth().start_ticks)
            );
            self.end_desktop_service_request_for_generation(request);
        }
    }

    pub(super) fn close_desktop_service_requests_for_instance(
        &mut self,
        application_instance: DesktopApplicationInstance,
    ) {
        let requests = self
            .desktop_service_requests
            .iter()
            .filter(|pending| pending.application_instance == application_instance)
            .map(|pending| pending.request)
            .collect::<Vec<_>>();
        for request in requests {
            let Some(index) = self
                .desktop_service_requests
                .iter()
                .position(|pending| pending.request == request)
            else {
                continue;
            };
            if self.wayland.desktop_error.is_some() {
                let pending = &mut self.desktop_service_requests[index];
                pending.transport_retired = true;
                pending.subscription_needs_restore = false;
                desktop_service::shutdown_call(&pending.connection);
                pending.descriptor.take();
                self.revoke_service_sockets_for_request(request);
                self.cancel_image_captures_for_request(request);
                continue;
            }
            let pending = self.desktop_service_requests.remove(index);
            desktop_service::shutdown_call(&pending.connection);
            self.revoke_service_sockets_for_request(request);
            self.cancel_image_captures_for_request(request);
            self.end_desktop_service_request_for_generation(request);
        }
    }

    /// Close before replacement so reload failure cannot retain stale callbacks or strand callers
    /// on the old worker.
    pub(super) fn close_active_desktop_service_requests(&mut self) {
        self.thread_authorities.close_active_desktop();
        // PAM also belongs to the current interaction. Withdraw it when a
        // snapshot starts and when preparation fails, before any new worker
        // exists, as well as at the eventual generation replacement.
        self.cancel_session_authentication();
        let requests = self
            .desktop_service_requests
            .iter()
            .filter(|pending| pending.active_desktop)
            .map(|pending| pending.request)
            .collect::<Vec<_>>();
        for request in requests {
            let Some(index) = self
                .desktop_service_requests
                .iter()
                .position(|pending| pending.request == request)
            else {
                continue;
            };
            let pending = self.desktop_service_requests.remove(index);
            desktop_service::shutdown_call(&pending.connection);
            self.revoke_service_sockets_for_request(request);
            self.cancel_image_captures_for_request(request);
            info!(
                event = "desktop_service_request_closed",
                request,
                application_id = %pending.application_id,
                reason = "generation_reload"
            );
            self.end_desktop_service_request_for_generation(request);
        }
    }

    /// Move the one descriptor of a pending service request into a generic
    /// renderer destination, preserving the request itself for the
    /// generation's eventual success/failure answer.
    pub(super) fn take_desktop_service_descriptor(&mut self, request: u64) -> Result<OwnedFd> {
        self.desktop_service_requests
            .iter_mut()
            .find(|pending| pending.request == request)
            .with_context(|| format!("desktop service request {request} is no longer pending"))?
            .descriptor
            .take()
            .map(crate::socket_end::EndOnDrop::into_inner)
            .with_context(|| format!("desktop service request {request} carries no descriptor"))
    }

    /// Establish a stream on this call's authenticated connection. Progress
    /// notifications use SendDesktopServiceEvent instead and keep their finite
    /// admission. No method name or other feature payload enters this decision.
    pub(super) fn establish_desktop_service_subscription(&mut self, request: u64, body: Vec<u8>) {
        let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|call| call.request == request)
        else {
            return;
        };
        let call = &self.desktop_service_requests[index];
        let already_established = call.lifetime == DesktopServiceLifetime::Subscription;
        let capacity_available = already_established
            || self.active_desktop_service_subscriptions()
                < self.desktop_service_limits.subscriptions;
        if !capacity_available
            || call.descriptor.is_some()
            || call.transport_retired
            || desktop_service::connection_closed(&call.connection)
        {
            warn!(
                event = "desktop_service_subscription_refused",
                request,
                reason = if !capacity_available {
                    "subscription_capacity"
                } else {
                    "request_unavailable"
                }
            );
            self.retire_desktop_service_connection(index);
            return;
        }
        if !already_established {
            if let Err(error) = bound_desktop_service_subscription(&call.connection) {
                warn!(event = "desktop_service_subscription_refused", request,
                    reason = "socket_budget", %error);
                self.retire_desktop_service_connection(index);
                return;
            }
        }
        // Sending is bounded and nonblocking. Do not take a subscription lease
        // or release its pending lease unless its initial message was queued.
        if body.len() > MAX_DESKTOP_SERVICE_MESSAGE_BYTES
            || desktop_service::answer_call(&call.connection, &body).is_err()
        {
            self.retire_desktop_service_connection(index);
            return;
        }
        if let Some(call) = self
            .desktop_service_requests
            .iter_mut()
            .find(|call| call.request == request)
        {
            call.lifetime = DesktopServiceLifetime::Subscription;
            call.subscription_needs_restore = false;
        }
    }

    /// Revalidate one stream at a time through the ordinary ordered exchange.
    /// The configured socket budget never becomes an event-queue requirement.
    pub(super) fn restore_desktop_service_subscriptions(&mut self) {
        for call in &mut self.desktop_service_requests {
            call.subscription_needs_restore =
                call.lifetime == DesktopServiceLifetime::Subscription && !call.transport_retired;
        }
        self.restore_next_desktop_service_subscription();
    }

    fn restore_next_desktop_service_subscription(&mut self) {
        if self.desktop_work.restoring_service_subscription() {
            return;
        }
        if let Some(request) = self
            .desktop_service_requests
            .iter()
            .find(|call| call.subscription_needs_restore)
            .map(|call| call.request)
        {
            self.dispatch_desktop_event(DesktopEvent::DesktopServiceSubscriptionRestored {
                request,
            });
        }
    }

    pub(super) fn finish_desktop_service_subscription_restore(&mut self, request: u64) {
        if let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|call| call.request == request && call.subscription_needs_restore)
        {
            self.retire_desktop_service_connection(index);
        }
        self.restore_next_desktop_service_subscription();
    }

    /// End access for every copy of a socket, including an incidental fork,
    /// before notifying policy that this exact ownership record is gone.
    fn retire_desktop_service_connection(&mut self, index: usize) {
        let pending = self.desktop_service_requests.remove(index);
        desktop_service::shutdown_call(&pending.connection);
        let request = pending.request;
        drop(pending);
        self.revoke_service_sockets_for_request(request);
        self.cancel_image_captures_for_request(request);
        self.end_desktop_service_request_for_generation(request);
    }

    /// A subscription uses the original authenticated socket, never a new
    /// destination chosen by generation policy. Backpressure closes the stream
    /// instead of blocking input or growing an unbounded broker queue.
    pub(super) fn send_desktop_service_event(&mut self, request: u64, body: Vec<u8>) {
        let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|p| p.request == request)
        else {
            return;
        };
        if self.desktop_service_requests[index].subscription_needs_restore {
            return;
        }
        let instance = self.desktop_service_requests[index].application_instance;
        if let Some(sandbox_app_id) = self.sandbox_app_id_for_instance(instance) {
            if let Some(file_reply) =
                application_sandbox::inspect_path_bearing_file_question_reply(&body)
            {
                let version = file_reply.version();
                let registered_bus = self.registered_application_bus(instance);
                let Ok(connection) = self.desktop_service_requests[index].connection.try_clone()
                else {
                    let fallback = application_sandbox::file_question_unavailable_body(
                        version,
                        "SeedDesk could not grant sandboxed document access for the selected file.",
                    );
                    if desktop_service::answer_call(
                        &self.desktop_service_requests[index].connection,
                        &fallback,
                    )
                    .is_err()
                    {
                        self.retire_desktop_service_connection(index);
                    }
                    return;
                };
                let connection_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(connection)));
                let worker_connection = std::rc::Rc::clone(&connection_cell);
                if self
                    .launch_worker(
                        Vec::new(),
                        move || {
                            application_sandbox::mediate_file_question_reply_over_bus(
                                registered_bus.as_ref(),
                                &sandbox_app_id,
                                file_reply,
                            )
                        },
                        move |runtime, mediated_body| {
                            if let Some(connection) = worker_connection.borrow_mut().take() {
                                if desktop_service::answer_call(&connection, &mediated_body)
                                    .is_err()
                                {
                                    if let Some(current) = runtime
                                        .desktop_service_requests
                                        .iter()
                                        .position(|p| p.request == request)
                                    {
                                        runtime.retire_desktop_service_connection(current);
                                    }
                                }
                            }
                        },
                    )
                    .is_err()
                {
                    if let Some(connection) = connection_cell.borrow_mut().take() {
                        let fallback = application_sandbox::file_question_unavailable_body(
                            version,
                            "Document mediation is busy for this sandboxed application.",
                        );
                        if desktop_service::answer_call(&connection, &fallback).is_err() {
                            self.retire_desktop_service_connection(index);
                        }
                    }
                }
                return;
            }
        }
        if body.len() <= MAX_DESKTOP_SERVICE_MESSAGE_BYTES
            && desktop_service::answer_call(&self.desktop_service_requests[index].connection, &body)
                .is_ok()
        {
            return;
        }
        self.retire_desktop_service_connection(index);
    }

    /// Labels a sandboxed caller by the launch's app name because calls arrive via the bus proxy
    /// whose own executable doesn't identify the app, while keeping the authenticated PID.
    fn describe_sandboxed_caller(
        &self,
        process: &mut DesktopServiceProcess,
        identity: &ApplicationConnectionIdentity,
    ) {
        if let Some(program) = self
            .application_children
            .iter()
            .rev()
            .find(|child| child.instance == identity.instance)
            .and_then(|child| child.sandbox.as_ref())
            .and_then(application_sandbox::RunningSandbox::caller_program)
        {
            process.program = program;
        }
    }

    /// Network capability applied to instance: SeedDesk sandboxes use their launch approval (or
    /// none if approved for Control Desktop, which can drive other apps anyway); other launches
    /// check per-request via verified_caller since one terminal can host multiple Flatpaks.
    fn confined_network(
        &self,
        instance: DesktopApplicationInstance,
        caller_network: Option<NetworkCapability>,
    ) -> Option<NetworkCapability> {
        match self
            .application_children
            .iter()
            .rev()
            .find(|child| child.instance == instance)
            .and_then(|child| child.sandbox.as_ref())
        {
            Some(sandbox) if sandbox.control_desktop => None,
            Some(sandbox) => Some(sandbox.network.clone()),
            None => caller_network,
        }
    }

    pub(super) fn sandboxed_application(
        &self,
        identity: &ApplicationConnectionIdentity,
    ) -> Option<ConfinedApplication> {
        self.sandbox_app_id_for_instance(identity.instance)
            .map(|sandbox_id| ConfinedApplication::Sandboxed {
                application_id: identity.application_id.clone(),
                sandbox_id,
            })
    }

    fn sandbox_app_id_for_instance(&self, instance: DesktopApplicationInstance) -> Option<String> {
        self.application_children
            .iter()
            .rev()
            .find(|child| child.instance == instance)
            .and_then(|child| child.sandbox.as_ref())
            .map(|sandbox| sandbox.app_id.clone())
    }

    pub(super) fn export_application_executable(&mut self, request: u64, application: &str) {
        use desktop_service::{ApplicationExecutableReply, APPLICATION_EXECUTABLE_VERSION};
        let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|pending| pending.request == request)
        else {
            return;
        };
        let exported = (|| -> Result<std::os::fd::OwnedFd> {
            let registered = self
                .application_registry
                .applications
                .get(application)
                .context("That application is no longer installed.")?;
            // Only installed payloads can be exported. A system recipe must
            // never turn the privileged broker into a reader of arbitrary files.
            ensure!(
                matches!(registered.spec.source, ApplicationSource::Bundled { .. }),
                "Only installed application payloads can be browsed this way."
            );
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&registered.executable)
                .context("The installed application could not be opened.")?;
            let metadata = file.metadata()?;
            ensure!(
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
                "The installed application is not an executable file."
            );
            Ok(file.into())
        })();
        let (reply, descriptor) = match exported {
            Ok(descriptor) => (
                ApplicationExecutableReply::Ready {
                    version: APPLICATION_EXECUTABLE_VERSION,
                },
                Some(descriptor),
            ),
            Err(error) => (
                ApplicationExecutableReply::Unavailable {
                    version: APPLICATION_EXECUTABLE_VERSION,
                    reason: format!("{error:#}"),
                },
                None,
            ),
        };
        let body =
            serde_json::to_vec(&reply).expect("application executable reply is serializable");
        self.revoke_service_sockets_for_request(request);
        self.cancel_image_captures_for_request(request);
        let pending = self.desktop_service_requests.remove(index);
        let result = match descriptor {
            Some(descriptor) => desktop_service::answer_call_with_descriptor(
                &pending.connection,
                &body,
                &descriptor,
            ),
            None => desktop_service::answer_call(&pending.connection, &body),
        };
        desktop_service::shutdown_call(&pending.connection);
        if let Err(error) = result {
            debug!(event = "desktop_service_answer_undeliverable", request, %error);
        }
    }

    pub(super) fn answer_desktop_service_request(&mut self, request: u64, body: Vec<u8>) {
        if body.len() > MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            error!(
                event = "desktop_service_answer_refused",
                request,
                reason = "body_limit"
            );
            return;
        }
        let Some(index) = self
            .desktop_service_requests
            .iter()
            .position(|pending| pending.request == request)
        else {
            return;
        };
        self.revoke_service_sockets_for_request(request);
        self.cancel_image_captures_for_request(request);
        let pending = self.desktop_service_requests.remove(index);
        if let Some(sandbox_app_id) = self.sandbox_app_id_for_instance(pending.application_instance)
        {
            if let Some(file_reply) =
                application_sandbox::inspect_path_bearing_file_question_reply(&body)
            {
                let version = file_reply.version();
                let registered_bus = self.registered_application_bus(pending.application_instance);
                let pending_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(pending)));
                let worker_pending = std::rc::Rc::clone(&pending_cell);
                if self
                    .launch_worker(
                        Vec::new(),
                        move || {
                            application_sandbox::mediate_file_question_reply_over_bus(
                                registered_bus.as_ref(),
                                &sandbox_app_id,
                                file_reply,
                            )
                        },
                        move |_runtime, mediated_body| {
                            if let Some(pending) = worker_pending.borrow_mut().take() {
                                let result = desktop_service::answer_call(
                                    &pending.connection,
                                    &mediated_body,
                                );
                                desktop_service::shutdown_call(&pending.connection);
                                match result {
                                    Ok(()) => info!(
                                        event = "desktop_service_request_answered",
                                        request,
                                        application_id = %pending.application_id
                                    ),
                                    Err(error) => debug!(
                                        event = "desktop_service_answer_undeliverable",
                                        request,
                                        application_id = %pending.application_id,
                                        error = %format_args!("{error:#}")
                                    ),
                                }
                            }
                        },
                    )
                    .is_err()
                {
                    if let Some(pending) = pending_cell.borrow_mut().take() {
                        let fallback = application_sandbox::file_question_unavailable_body(
                            version,
                            "Document mediation is busy for this sandboxed application.",
                        );
                        let _ = desktop_service::answer_call(&pending.connection, &fallback);
                        desktop_service::shutdown_call(&pending.connection);
                    }
                }
                return;
            }
        }
        let result = desktop_service::answer_call(&pending.connection, &body);
        desktop_service::shutdown_call(&pending.connection);
        match result {
            Ok(()) => info!(
                event = "desktop_service_request_answered",
                request,
                application_id = %pending.application_id
            ),
            Err(error) => debug!(
                event = "desktop_service_answer_undeliverable",
                request,
                application_id = %pending.application_id,
                error = %format_args!("{error:#}")
            ),
        }
    }

    fn read_application_session_control(application: &ApplicationChild) -> Vec<ServiceRecord> {
        SERVICE_KINDS
            .into_iter()
            .filter_map(|kind| {
                match session_control::read_service_record(&application.runtime_directory, kind) {
                    Ok(Some(record)) => {
                        let producer = record.producer;
                        let belongs_to_launch =
                            process_belongs_to_launch(producer.pid, application.child.id());
                        let start_matches =
                            fs::read_to_string(format!("/proc/{}/stat", producer.pid))
                                .ok()
                                .and_then(|stat| session_control::process_start_ticks(&stat).ok())
                                == Some(producer.start_ticks);
                        if belongs_to_launch && start_matches {
                            Some(record)
                        } else {
                            warn!(
                                event = "application_session_control_record_rejected",
                                application_id = %application.application_id,
                                "the publication does not name a live process in its tracked launch"
                            );
                            None
                        }
                    }
                    Ok(None) => None,
                    Err(error) => {
                        warn!(
                            event = "application_session_control_record_rejected",
                            application_id = %application.application_id,
                            %error
                        );
                        None
                    }
                }
            })
            .collect()
    }

    pub(super) fn rebuild_application_session_control(&mut self) -> bool {
        let mut inhibitors = BTreeMap::<(String, u32), u32>::new();
        let mut participants = BTreeMap::<(String, Option<u64>, ParticipantState), u32>::new();
        let mut items = 0usize;
        let mut capacity_exhausted = false;
        for application in &self.application_children {
            for record in &application.session_control {
                for inhibitor in &record.inhibitors {
                    if items >= MAX_APPLICATION_SESSION_CONTROL_ITEMS {
                        capacity_exhausted = true;
                        continue;
                    }
                    let key = (application.application_id.clone(), inhibitor.flags);
                    if let Some(count) = inhibitors.get_mut(&key) {
                        *count += 1;
                        items += 1;
                    } else if inhibitors.len() < MAX_APPLICATION_INHIBITOR_GROUPS {
                        inhibitors.insert(key, 1);
                        items += 1;
                    } else {
                        capacity_exhausted = true;
                    }
                }
                for participant in &record.participants {
                    if items >= MAX_APPLICATION_SESSION_CONTROL_ITEMS {
                        capacity_exhausted = true;
                        continue;
                    }
                    let key = (
                        application.application_id.clone(),
                        participant.transaction,
                        participant.state,
                    );
                    if let Some(count) = participants.get_mut(&key) {
                        *count += 1;
                        items += 1;
                    } else if participants.len() < MAX_APPLICATION_PARTICIPANT_GROUPS {
                        participants.insert(key, 1);
                        items += 1;
                    } else {
                        capacity_exhausted = true;
                    }
                }
            }
        }
        let current = ApplicationSessionControl {
            inhibitors: inhibitors
                .into_iter()
                .map(|((application_id, flags), count)| ApplicationInhibitor {
                    application_id,
                    flags,
                    count,
                })
                .collect(),
            participants: participants
                .into_iter()
                .map(|((application_id, transaction, state), count)| {
                    ApplicationEndSessionParticipant {
                        application_id,
                        transaction,
                        state,
                        count,
                    }
                })
                .collect(),
            capacity_exhausted,
        };
        if current == self.wayland.desktop_application_session_control {
            return false;
        }
        self.wayland.desktop_application_session_control = current;
        true
    }

    fn refresh_application_session_control_for_process(&mut self, pid: u32) -> bool {
        let Some(index) = self
            .application_children
            .iter()
            .rposition(|application| process_belongs_to_launch(pid, application.child.id()))
        else {
            warn!(
                event = "application_session_control_notification_rejected",
                pid, "the notifying process belongs to no tracked application launch"
            );
            return false;
        };
        Self::publish_session_status(
            &self.application_children[index],
            self.wayland.desktop_appearance.lock_screen,
        );
        let records = Self::read_application_session_control(&self.application_children[index]);
        self.application_children[index].session_control = records;
        self.rebuild_application_session_control()
    }

    pub(super) fn refresh_all_application_session_control(&mut self) -> bool {
        for application in &mut self.application_children {
            application.session_control = Self::read_application_session_control(application);
        }
        self.rebuild_application_session_control()
    }

    fn publish_session_status(application: &ApplicationChild, locked: bool) {
        if let Err(error) = session_control::write_session_status(
            &application.runtime_directory,
            session_control::SessionStatus::new(locked),
        ) {
            warn!(event = "application_session_status_failed", application_id = %application.application_id, %error);
        }
    }

    pub(super) fn publish_application_session_status(&self, locked: bool) {
        for application in &self.application_children {
            Self::publish_session_status(application, locked);
        }
    }

    pub(super) fn set_application_end_session_phase(
        &self,
        transaction: u64,
        phase: EndSessionPhase,
    ) {
        let command = session_control::EndSessionCommand::new(transaction, phase);
        for application in &self.application_children {
            if let Err(error) =
                session_control::write_end_session_command(&application.runtime_directory, command)
            {
                warn!(
                    event = "application_end_session_command_failed",
                    application_id = %application.application_id,
                    ?phase,
                    %error,
                    "this application remains an unresolved participant"
                );
            }
        }
    }

    /// Drained explicitly here because X11 requests arrive on their own source rather than the
    /// Wayland dispatch.
    pub(super) fn forward_client_window_requests(&mut self) {
        self.forward_pending_window_move();
        self.forward_window_state_requests();
    }

    pub(super) fn forward_pending_window_move(&mut self) {
        if let Some(request) = self.wayland.pending_move_request.take() {
            self.dispatch_desktop_event(DesktopEvent::WindowMoveRequested {
                window: request.window,
                button: request.button,
                move_origin: request.move_origin,
                grab_offset: request.grab_offset,
                drag_id: request.drag_id,
            });
        }
    }

    /// Hand every widget-extension request or asynchronous provider answer to
    /// the generation in wire order, outside the Wayland protocol callback
    /// that collected it.
    pub(super) fn forward_client_events(&mut self) {
        self.wayland
            .window_probes
            .retain(|probe| probe.client.alive());
        self.refresh_delivery_routing();
        if let Some(pending) = self.wayland.keyboard_delivery.pending {
            let neutral = self.pressed_keys.values().all(HashSet::is_empty)
                && self.wayland.keyboard.pressed_keys().is_empty()
                && !self.wayland.keyboard.has_forwarded_keys()
                && !self.desktop_work.keys_queued();
            self.wayland.adopt_keyboard_delivery(Some(pending), neutral);
            self.refresh_delivery_routing();
        }
        if self.capture_encoder.pending.as_ref().is_some_and(|job| matches!(&job.destination,CaptureEncodeDestination::Clipboard { picture } if *picture != self.wayland.clipboard_picture_job)) { self.capture_encoder.pending=None; }
        for PendingClientEvent { event, requester } in self.wayland.pending_client_events.take() {
            // A program catching up with a moving window is news at the moment
            // it arrives: the generation's clock is first brought to it, as a
            // wake-up brings it, so what follows is timed where it happened.
            if matches!(event, DesktopEvent::WindowRedrawn { .. })
                && self.desktop_wake_clock.is_some()
            {
                self.queue_desktop_work(DesktopWork::Wake);
            }
            // Each is charged to the connection whose request produced it:
            // one asking without end is disconnected, and the generation
            // every other program depends on is not given up on.
            self.dispatch_client_event(requester, event);
        }
    }

    pub(super) fn start_initial_session(&mut self) -> Result<()> {
        let nodes = self.sorted_device_nodes();
        for node in nodes {
            self.scan_connectors(node)?;
        }
        if self.surface_count() == 0 {
            bail!("the discovered DRM devices have no connected desktop output with an advertised mode");
        }
        self.rebuild_output_layout()?;
        self.model.activate();
        self.refresh_session_hid_access();
        info!(event = "session_activated", initial = true);
        self.redraw_all();
        Ok(())
    }
}
