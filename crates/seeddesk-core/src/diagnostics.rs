use std::{
    backtrace::Backtrace,
    env,
    io::{self, IsTerminal, Write},
    os::{
        fd::{AsRawFd, BorrowedFd, RawFd},
        linux::net::SocketAddrExt,
        unix::{
            ffi::OsStrExt,
            net::{SocketAddr, UnixDatagram, UnixStream},
        },
    },
    panic,
    path::Path,
};

use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    fmt,
    layer::SubscriberExt,
    util::SubscriberInitExt,
    Layer,
};

use crate::build_identity::build_id;

/// Environment variable naming this run, inherited by every desktop-launched program so
/// self-measurements file under the same session as the broker's performance record.
pub const RUN_ID_ENV: &str = "SEEDDESK_RUN_ID";

#[derive(Clone, Debug)]
pub struct RunIdentity {
    pub run_id: String,
    pub build_id: String,
    pub pid: u32,
}

impl RunIdentity {
    #[must_use]
    pub fn from_environment() -> Self {
        Self {
            run_id: env::var(RUN_ID_ENV).unwrap_or_else(|_| uuid::Uuid::new_v4().to_string()),
            build_id: build_id().to_owned(),
            pid: std::process::id(),
        }
    }
}

/// Uses Targets instead of env-filter to avoid pulling a regex engine into binaries.
fn log_filter() -> Targets {
    env::var("RUST_LOG")
        .ok()
        .and_then(|directives| directives.parse().ok())
        .unwrap_or_else(|| {
            Targets::new()
                .with_target("seeddesk", LevelFilter::INFO)
                .with_default(LevelFilter::WARN)
        })
}

pub fn initialize(identity: &RunIdentity) {
    // The filter sits below every other layer, so it selects the native
    // journal's events as well as the structured records.
    tracing_subscriber::registry()
        .with(log_filter())
        .with(
            fmt::layer()
                .json()
                // Write JSON logs to stderr because display managers like SDDM discard stdout.
                .with_writer(io::stderr)
                .with_current_span(true)
                .with_span_list(true),
        )
        .with(BrokerJournal)
        .init();

    let run_id = identity.run_id.clone();
    panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        let location = info
            .location()
            .map_or_else(|| "unknown".to_owned(), ToString::to_string);
        tracing::error!(
            event = "panic",
            %run_id,
            %payload,
            %location,
            thread = ?std::thread::current().name(),
            backtrace = %Backtrace::force_capture(),
            "SeedDesk panicked"
        );
        // Enforce fail-stop in dev profiles matching release panic=abort.
        std::process::abort();
    }));
}

/// Initializes tracing for short-lived broker helpers onto stderr with the same JSON format and
/// filter as the broker; helper stdout is deliberately closed (writing to it would hit an unread
/// pipe) while stderr inherits the service's stream.
pub fn initialize_helper() {
    // A helper that could not install a recorder still has work to do, and the
    // only thing lost is the record of it.
    let _ = tracing_subscriber::registry()
        .with(log_filter())
        .with(fmt::layer().json().with_writer(io::stderr))
        .try_init();
}

/// The event vocabulary shared by the broker's native writer and safe reader.
pub const SAFE_BROKER_EVENT_NAMES: &[&str] = &[
    "startup",
    "startup_stage",
    "host_limit_raised",
    "host_limit_sufficient",
    "host_limit_unreadable",
    "host_limit_unwritable",
    "ready",
    "shutdown",
    "waiting_for_session_activation",
    "session_activated",
    "session_paused",
    "session_activation_failed",
    "session_activation_interrupted",
    "active_without_outputs",
    "all_outputs_disconnected",
    "output_connected",
    "output_disconnected",
    "output_layout_changed",
    "output_mode_changed",
    "display_configuration_failed",
    "device_added",
    "device_removed",
    "input_thread_lost",
    "input_policy_failed",
    "input_suspend_failed",
    "keyboard_policy_applied",
    "pointer_constraint_granted",
    "pointer_constraint_released",
    "desktop_generation_started",
    "desktop_generation_activated",
    "desktop_generation_exited",
    "desktop_generation_unresponsive",
    "desktop_reload_armed",
    "desktop_reload_started",
    "desktop_reload_failed",
    "desktop_reload_kept_canonical",
    "desktop_service_request_unnamed",
    "generation_snapshot_started",
    "generation_snapshot_prepared",
    "generation_snapshot_cancelled",
    "generation_snapshot_superseded",
    "generation_snapshot_result_lost",
    "render_failed",
    "render_after_flip_failed",
    "render_interrupted_by_vt_release",
    "frame_submitted",
    "page_flip_completed",
    "page_flip_finalize_failed",
    "presentation_global_published",
    "drm_access_lost",
    "drm_access_revoked_before_pause",
    "drm_access_loss_unverified",
    "drm_event_error",
    "drm_topology_change_failed",
    "dmabuf_import_rejected",
    "dmabuf_import_unclaimed",
    "application_launch_failed",
    "application_process_failed",
    "application_process_exited",
    "application_crash_recorder_unavailable",
    "application_crash_capsule_started",
    "application_crash_capsule_completed",
    "application_crash_capsule_failed",
    "application_crash_capsule_queue_full",
    "xwayland_start_failed",
    "xwayland_exited",
    "xwayland_window_manager_failed",
    "xwayland_unavailable",
    "xwayland_launcher_not_withdrawn",
    "xwayland_explicit_sync_absent",
    "wayland_client_backpressure",
    "wayland_client_backpressure_relieved",
    "wayland_client_backpressure_disconnect",
    "wayland_client_queue_observation_failed",
    "wayland_client_send_buffer_configuration_failed",
    "wayland_client_protocol_error",
    "wayland_protocol_error_sent",
    "performance_snapshot_failed",
    "performance_snapshot_written",
    "performance_capture_window_started",
    "watchdog_notify_failed",
    "readiness_notify_failed",
    "stopping_notify_failed",
    "vt_switch_failed",
    "vt_switch_quiescence_unverified",
    "sound_device_access_failed",
];

const JOURNAL_SOCKET: &str = "/run/systemd/journal/socket";
const MAX_JOURNAL_MESSAGE_BYTES: usize = 8 * 1024;

/// Drop on full/unavailable journal; never fall back to an inherited stream whose credentials name
/// its opener.
pub fn journal_message(message: &str, priority: u8) -> io::Result<()> {
    let bytes = journal_datagram(message, priority)?;
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    socket.send_to(&bytes, JOURNAL_SOCKET)?;
    Ok(())
}

/// Native protocol: newline-free values use KEY=value; multiline values use
/// KEY, newline, little-endian u64 length, value, newline. Trusted underscore
/// fields are added by journald from the sender's kernel credentials.
fn journal_datagram(message: &str, priority: u8) -> io::Result<Vec<u8>> {
    if message.len() > MAX_JOURNAL_MESSAGE_BYTES || priority > 7 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid native journal entry",
        ));
    }
    let mut bytes = format!(
        "PRIORITY={priority}\nSYSLOG_IDENTIFIER={}\n",
        crate::system::SERVICE_JOURNAL_IDENTIFIER
    )
    .into_bytes();
    if message.contains('\n') {
        bytes.extend_from_slice(b"MESSAGE\n");
        bytes.extend_from_slice(&(message.len() as u64).to_le_bytes());
    } else {
        bytes.extend_from_slice(b"MESSAGE=");
    }
    bytes.extend_from_slice(message.as_bytes());
    bytes.push(b'\n');
    Ok(bytes)
}

/// Where systemd connects a unit's `StandardOutput=journal` streams.
const JOURNAL_STREAM_SOCKET: &str = "/run/systemd/journal/stdout";

/// Systemd stdout stream header: no unit, priority 6, honor <N> prefixes, no forward.
fn journal_stream_at(socket: &Path, identifier: &str) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    stream.shutdown(std::net::Shutdown::Read)?;
    (&stream).write_all(format!("{identifier}\n\n6\n1\n0\n0\n0\n").as_bytes())?;
    Ok(stream)
}

/// Redirects stdout/stderr to the desktop journal stream (returning count moved, unchanged without
/// journald) unless already on a journal stream or terminal. Needed on every restart because
/// display-manager logins can retain non-journal session logs or null fds, hiding
/// desktop_event_failed, recovery records, and generation panics.
pub fn file_output_in_journal() -> io::Result<usize> {
    let _ = io::stdout().flush();
    file_output_in_journal_at(
        Path::new(JOURNAL_STREAM_SOCKET),
        crate::system::SERVICE_JOURNAL_IDENTIFIER,
        &[libc::STDOUT_FILENO, libc::STDERR_FILENO],
    )
}

fn file_output_in_journal_at(
    socket: &Path,
    identifier: &str,
    outputs: &[RawFd],
) -> io::Result<usize> {
    let mut stream = None;
    let mut moved = 0;
    for &output in outputs {
        // SAFETY: the caller's descriptors stay open for this call, and this
        // borrow only reads what each one is.
        if output_is_kept(unsafe { BorrowedFd::borrow_raw(output) }, socket) {
            continue;
        }
        if stream.is_none() {
            stream = Some(journal_stream_at(socket, identifier)?);
        }
        let journal = stream.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        // SAFETY: both descriptors are open; `output` is replaced atomically
        // and the stream's own descriptor is closed when it is dropped.
        if unsafe { libc::dup2(journal, output) } < 0 {
            return Err(io::Error::last_os_error());
        }
        moved += 1;
    }
    Ok(moved)
}

fn output_is_kept(output: BorrowedFd<'_>, socket: &Path) -> bool {
    output.is_terminal()
        || output
            .try_clone_to_owned()
            .and_then(|owned| UnixStream::from(owned).peer_addr())
            .is_ok_and(|peer| peer.as_pathname() == Some(socket))
}

struct BrokerJournal;

#[derive(Default)]
struct EventName(Option<String>);
impl tracing::field::Visit for EventName {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "event" {
            self.0 = Some(value.to_owned());
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "event" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

fn broker_journal_message(event: &tracing::Event<'_>) -> Option<(String, u8)> {
    let mut name = EventName::default();
    event.record(&mut name);
    let name = name
        .0
        .filter(|name| SAFE_BROKER_EVENT_NAMES.contains(&name.as_str()))?;
    let priority = match *event.metadata().level() {
        tracing::Level::ERROR => 3,
        tracing::Level::WARN => 4,
        tracing::Level::INFO => 6,
        tracing::Level::DEBUG | tracing::Level::TRACE => 7,
    };
    Some((
        serde_json::json!({"fields":{"event":name}}).to_string(),
        priority,
    ))
}

impl<S: tracing::Subscriber> Layer<S> for BrokerJournal {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if let Some((message, priority)) = broker_journal_message(event) {
            #[cfg(not(test))]
            let _ = journal_message(&message, priority);
            #[cfg(test)]
            let _ = (message, priority);
        }
    }
}

pub fn notify_systemd(message: &str) -> io::Result<()> {
    notify_systemd_at(
        env::var_os("NOTIFY_SOCKET").as_deref().map(Path::new),
        message,
    )
}

fn notify_systemd_at(socket: Option<&Path>, message: &str) -> io::Result<()> {
    let Some(socket) = socket else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "NOTIFY_SOCKET is missing; SeedDesk must run as Type=notify",
        ));
    };
    send_systemd_message(socket, message)
}

fn send_systemd_message(socket: &Path, message: &str) -> io::Result<()> {
    let datagram = UnixDatagram::unbound()?;
    match notify_target(socket) {
        NotifyTarget::Abstract(name) => {
            let address = SocketAddr::from_abstract_name(name)?;
            datagram.send_to_addr(message.as_bytes(), &address)?;
        }
        NotifyTarget::Filesystem(path) => {
            datagram.send_to(message.as_bytes(), path)?;
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum NotifyTarget<'a> {
    Abstract(&'a [u8]),
    Filesystem(&'a Path),
}

fn notify_target(socket: &Path) -> NotifyTarget<'_> {
    socket
        .as_os_str()
        .as_bytes()
        .strip_prefix(b"@")
        .map_or(NotifyTarget::Filesystem(socket), NotifyTarget::Abstract)
}

#[must_use]
pub fn watchdog_interval() -> Option<std::time::Duration> {
    let usec = env::var("WATCHDOG_USEC").ok()?.parse::<u64>().ok()?;
    (usec > 0).then(|| std::time::Duration::from_micros(usec / 2))
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod tests;
