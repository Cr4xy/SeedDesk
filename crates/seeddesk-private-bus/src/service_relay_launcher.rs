//! The accepted holder's clean private-bus launch contract.
//!
//! Static generation configuration and activation files remain trusted account
//! sources. Bus clients may not mutate the activation environment through the
//! protocol, and a helper started directly by an application never joins the
//! original daemon's separate session. This is deliberately not host isolation
//! from deliberate edits to the account's trusted sources or runtime.

use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

fn await_admission_socket(socket: impl Read + AsRawFd) -> Result<()> {
    let mut socket = seeddesk_core::socket_end::EndOnDrop::new(socket);
    let mut admitted = [0];
    socket
        .read_exact(&mut admitted)
        .context("launcher was not admitted by the desktop")?;
    ensure!(
        admitted[0] == seeddesk_core::service_principal::SERVICE_LAUNCH_ADMITTED,
        "invalid launcher admission reply"
    );
    Ok(())
}

/// Sequencing only; the broker authenticates the launcher separately on registration.
pub fn wait_for_admission() -> Result<()> {
    let Some(value) =
        std::env::var_os(seeddesk_core::service_principal::SERVICE_LAUNCH_ADMISSION_ENV)
    else {
        return Ok(());
    };
    std::env::remove_var(seeddesk_core::service_principal::SERVICE_LAUNCH_ADMISSION_ENV);
    let expected = seeddesk_core::descriptor_slots::Slot::SERVICE_LAUNCH_ADMISSION.number();
    ensure!(
        value == expected.to_string().as_str(),
        "invalid inherited launcher admission descriptor"
    );
    // SAFETY: F_GETFD only validates the inherited descriptor. At this early
    // process entry no Rust object owns this deliberately inherited socket.
    ensure!(
        unsafe { libc::fcntl(expected, libc::F_GETFD) } >= 0,
        "launcher admission socket is missing"
    );
    // SAFETY: this validated descriptor is transferred once by the broker's
    // spawn mapping and consumed before any other service or thread starts.
    await_admission_socket(unsafe { File::from_raw_fd(expected) })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BusPolicyOptions {
    /// When true, deny owning or sending to desktop keyring / Secret Service
    /// well-known D-Bus names in `<policy context="mandatory">`.
    pub deny_keyring: bool,
}

pub struct ProtectedBusConfiguration(File);

impl ProtectedBusConfiguration {
    pub fn new(configuration: Option<&Path>) -> Result<Self> {
        Self::new_with_policy(configuration, BusPolicyOptions::default())
    }

    pub fn new_with_policy(
        configuration: Option<&Path>,
        options: BusPolicyOptions,
    ) -> Result<Self> {
        let include = configuration.unwrap_or(Path::new("/usr/share/dbus-1/session.conf"));
        let include = include
            .to_str()
            .context("private bus configuration is not UTF-8")?;
        ensure!(
            include.len() <= 4096 && !include.contains(['\0', '\n', '\r']),
            "private bus configuration path is invalid"
        );
        let include = include
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;");
        // Keep the sealed memfd open for the daemon's lifetime so ReloadConfig cannot drop
        // mandatory policy.
        let keyring_rules = if options.deny_keyring {
            "<deny own=\"org.freedesktop.secrets\"/>\n\
             <deny send_destination=\"org.freedesktop.secrets\"/>\n\
             <deny own=\"org.gnome.keyring\"/>\n\
             <deny send_destination=\"org.gnome.keyring\"/>\n"
        } else {
            ""
        };
        let contents = format!(
            "<busconfig><include>{include}</include>\n\
             <policy context=\"mandatory\">\n\
             <deny send_destination=\"org.freedesktop.DBus\" \
             send_path=\"*\" send_member=\"UpdateActivationEnvironment\"/>\n\
             {keyring_rules}\
             </policy></busconfig>\n"
        );
        // SAFETY: the static NUL-terminated name is valid for this syscall.
        let descriptor = unsafe {
            libc::memfd_create(
                c"seeddesk-private-bus-policy".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        ensure!(
            descriptor >= 0,
            "create immutable private bus policy: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: the successful syscall transfers this descriptor to File.
        let mut file = unsafe { File::from_raw_fd(descriptor) };
        file.write_all(contents.as_bytes())?;
        let seals =
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
        // SAFETY: F_ADD_SEALS changes flags of this owned memfd only.
        ensure!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } == 0,
            "seal private bus policy: {}",
            std::io::Error::last_os_error()
        );
        Ok(Self(file))
    }

    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            self.0.as_raw_fd()
        ))
    }
}

fn daemon_environment_name(name: &OsStr) -> bool {
    // Owned Rust test helpers need the existing control/admission records and
    // manual clock. These names grant no production environment exception.
    #[cfg(any(test, feature = "fault-injection"))]
    if name
        .to_str()
        .is_some_and(|name| name.starts_with("SEEDDESK_TEST_") || name == "SEEDDESK_SEALED_TEST")
    {
        return true;
    }
    // These broker-provided endpoints are required by activated services in
    // account mode. Their consumers validate them against the session layout.
    if name == seeddesk_core::clock::HARNESS_CLOCK_VARIABLE
        || name == seeddesk_core::session_control::NOTIFY_SOCKET_ENV
        || name == seeddesk_core::desktop_protocol::IDLE_INHIBITOR_BROKER_ENV
        || name == seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT
        || name == seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT
    {
        return true;
    }
    matches!(
        name.to_str(),
        Some(
            "HOME"
                | "USER"
                | "LOGNAME"
                | "PATH"
                | "LANG"
                | "LC_ALL"
                | "LC_CTYPE"
                | "XDG_RUNTIME_DIR"
                | "XDG_CONFIG_HOME"
                | "XDG_CONFIG_DIRS"
                | "XDG_DATA_HOME"
                | "XDG_DATA_DIRS"
                | "XDG_CURRENT_DESKTOP"
                | "XDG_SESSION_DESKTOP"
                | "XDG_SESSION_TYPE"
                | "DESKTOP_SESSION"
                | "GNOME_DESKTOP_SESSION_ID"
                | "DISPLAY"
                | "XAUTHORITY"
                | "WAYLAND_DISPLAY"
                | "PULSE_SERVER"
                | "PIPEWIRE_RUNTIME_DIR"
                | "GDK_BACKEND"
                | "GTK_USE_PORTAL"
                | "SEEDDESK_RUNTIME_LAYOUT"
                | "SEEDDESK_OPEN_HELPER"
                | "SEEDDESK_PERFORMANCE"
                | "SEEDDESK_RUN_ID"
        )
    )
}

pub fn clear_daemon_environment(command: &mut Command) {
    command
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| daemon_environment_name(name)));
}

/// Called only by the accepted broker-spawned root after its original daemon
/// starts and before any client program. The broker finds and pins that direct
/// child itself; neither an address nor a caller-supplied PID is authority.
pub fn register_original_domain() -> Result<bool> {
    // SAFETY: getuid reads the current account identity only.
    let uid = unsafe { libc::getuid() };
    seeddesk_core::desktop_service::register_principal_relay(
        &seeddesk_core::desktop_service::socket_path(uid),
        Duration::from_secs(2),
    )
}

/// Deterministic backoff schedule for transient `Busy` private-bus
/// registration refusals (for example, when all broker launch worker slots are
/// occupied by concurrent application startups).
pub const REGISTRATION_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1000),
    Duration::from_millis(1000),
];

pub const REGISTRATION_RETRY_BACKOFF: seeddesk_core::clock::Timer =
    seeddesk_core::clock::Timer::named("private_bus.registration_retry_backoff");

fn wait_for_registration_retry(delay: Duration) {
    let backoff = REGISTRATION_RETRY_BACKOFF.until(seeddesk_core::clock::behaviour() + delay);
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt the broker's busy refusal offers no wake event; bounded backoff on behaviour time spaces retries
    let _ = seeddesk_wait::pause(&backoff);
}

#[derive(Debug)]
pub enum EndpointRegistration {
    Registered(seeddesk_core::desktop_service::LaunchBusRegistration),
    BusyExhausted {
        refusal: seeddesk_core::desktop_service::launch_bus::LaunchBusRefusal,
        attempts: usize,
    },
    Refused(seeddesk_core::desktop_service::launch_bus::LaunchBusRefusal),
    Unavailable(anyhow::Error),
}

impl EndpointRegistration {
    #[must_use]
    pub fn diagnostic_note(&self) -> Option<String> {
        match self {
            Self::Registered(_) => None,
            Self::BusyExhausted { refusal, attempts } => Some(format!(
                "busy ({}) after {attempts} attempts",
                refusal.reason
            )),
            Self::Refused(refusal) => {
                Some(format!("refused ({:?}: {})", refusal.kind, refusal.reason))
            }
            Self::Unavailable(error) => Some(format!("{error:#}")),
        }
    }

    #[must_use]
    pub fn user_error_message(&self) -> Option<String> {
        use seeddesk_core::desktop_service::launch_bus::LaunchBusRefusalKind;
        match self {
            Self::Registered(_) => None,
            Self::BusyExhausted { refusal, .. } => Some(format!(
                "SeedDesk could not set up this application's connection to the desktop, so it did not start: {}. Wait a moment and try again.",
                refusal.reason
            )),
            Self::Refused(refusal) => {
                let guidance = match refusal.kind {
                    LaunchBusRefusalKind::DescriptorsExhausted => {
                        "Close some windows and try again, or restart SeedDesk if that does not help."
                    }
                    LaunchBusRefusalKind::Busy => "Wait a moment and try again.",
                    LaunchBusRefusalKind::InvalidRegistration
                    | LaunchBusRefusalKind::AlreadyRegistered
                    | LaunchBusRefusalKind::LaunchEnded
                    | LaunchBusRefusalKind::VerificationFailed => {
                        "Try starting the application again, or restart SeedDesk if the problem continues."
                    }
                };
                Some(format!(
                    "SeedDesk could not set up this application's connection to the desktop, so it did not start: {}. {guidance}",
                    refusal.reason
                ))
            }
            Self::Unavailable(error) => Some(format!(
                "SeedDesk could not set up this application's connection to the desktop, so it did not start: {error:#}. Try starting the application again, or restart SeedDesk if the problem continues."
            )),
        }
    }
}

/// Give the broker exclusive I/O on a dedicated, Hello-complete connection.
/// The short-lived verification socket and the returned lifetime registration
/// are separate; the verification stream is never reused for cooperation.
pub fn register_endpoint(
    path: &Path,
) -> Result<seeddesk_core::desktop_service::launch_bus::LaunchBusRegistrationOutcome> {
    // SAFETY: getuid reads the accepted holder's own account identity.
    let uid = unsafe { libc::getuid() };
    register_endpoint_at(
        &seeddesk_core::desktop_service::socket_path(uid),
        path,
        Duration::from_secs(2),
    )
}

pub fn register_endpoint_at(
    relay: &Path,
    path: &Path,
    timeout: Duration,
) -> Result<seeddesk_core::desktop_service::launch_bus::LaunchBusRegistrationOutcome> {
    use seeddesk_core::dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
    // SAFETY: getuid reads the accepted holder's own account identity.
    let uid = unsafe { libc::getuid() };
    let mut connection = Connection::open(path, uid)?;
    let serial = connection.send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetId"))?;
    let reply = connection.await_reply(serial)?;
    let [Value::Str(guid)] = reply.body.as_slice() else {
        anyhow::bail!("the private bus did not identify its GUID");
    };
    // SAFETY: duplicate a live descriptor into separately owned Rust storage.
    // No pending request or reply remains on the dedicated connection.
    let duplicate = unsafe { libc::fcntl(connection.fd(), libc::F_DUPFD_CLOEXEC, 3) };
    anyhow::ensure!(
        duplicate >= 0,
        "duplicate private bus verification socket: {}",
        std::io::Error::last_os_error()
    );
    let socket = std::os::unix::net::UnixStream::from(unsafe {
        std::os::fd::OwnedFd::from_raw_fd(duplicate)
    });
    seeddesk_core::desktop_service::register_launch_bus(relay, &socket, path, guid, timeout)
}

/// Open a fresh verification connection per Busy retry because the broker takes ownership of the
/// previous stream.
pub fn register_endpoint_with_retries(path: &Path) -> EndpointRegistration {
    register_endpoint_retrying(
        || register_endpoint(path),
        REGISTRATION_RETRY_BACKOFFS,
        wait_for_registration_retry,
    )
}

pub(crate) fn register_endpoint_retrying(
    mut attempt: impl FnMut() -> Result<
        seeddesk_core::desktop_service::launch_bus::LaunchBusRegistrationOutcome,
    >,
    backoffs: &[Duration],
    mut wait: impl FnMut(Duration),
) -> EndpointRegistration {
    use seeddesk_core::desktop_service::launch_bus::LaunchBusRegistrationOutcome;
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        match attempt() {
            Ok(LaunchBusRegistrationOutcome::Registered(registration)) => {
                return EndpointRegistration::Registered(registration);
            }
            Ok(LaunchBusRegistrationOutcome::Busy(refusal)) => {
                if let Some(&delay) = backoffs.get(attempts - 1) {
                    wait(delay);
                    continue;
                }
                return EndpointRegistration::BusyExhausted { refusal, attempts };
            }
            Ok(LaunchBusRegistrationOutcome::Refused(refusal)) => {
                return EndpointRegistration::Refused(refusal);
            }
            Err(error) => return EndpointRegistration::Unavailable(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::os::unix::net::UnixStream;

    #[test]
    fn a_launcher_requires_positive_admission_and_aborts_on_withdrawal() {
        let (mut broker, launcher) = UnixStream::pair().unwrap();
        broker
            .write_all(&[seeddesk_core::service_principal::SERVICE_LAUNCH_ADMITTED])
            .unwrap();
        await_admission_socket(launcher).unwrap();
        let (broker, launcher) = UnixStream::pair().unwrap();
        let _copy = broker.try_clone().unwrap();
        seeddesk_core::socket_end::end_socket(&broker);
        assert!(await_admission_socket(launcher).is_err());
        let (mut broker, launcher) = UnixStream::pair().unwrap();
        broker.write_all(&[0]).unwrap();
        assert!(await_admission_socket(launcher).is_err());
    }

    #[test]
    fn a_private_bus_policy_cannot_be_rewritten_or_truncated() {
        let policy = ProtectedBusConfiguration::new(Some(Path::new("/trusted/a&b.conf"))).unwrap();
        let contents = std::fs::read_to_string(policy.path()).unwrap();
        assert!(contents.contains("a&amp;b.conf"));
        assert!(contents.contains("context=\"mandatory\""));
        assert!(contents.contains("send_member=\"UpdateActivationEnvironment\""));
        assert!(contents.contains("send_path=\"*\""));
        assert!(policy.0.write_at(b"<busconfig/>", 0).is_err());
        assert!(policy.0.set_len(0).is_err());
        assert!(ProtectedBusConfiguration::new(Some(Path::new("/bad\ninclude"))).is_err());
    }

    #[test]
    fn deny_keyring_policy_seals_secret_service_denials_in_memfd() {
        let denied = ProtectedBusConfiguration::new_with_policy(
            Some(Path::new("/trusted/session.conf")),
            BusPolicyOptions { deny_keyring: true },
        )
        .unwrap();
        let denied_contents = std::fs::read_to_string(denied.path()).unwrap();
        assert!(denied_contents.contains("<policy context=\"mandatory\">"));
        assert!(denied_contents.contains("send_member=\"UpdateActivationEnvironment\""));
        assert!(denied_contents.contains("<deny own=\"org.freedesktop.secrets\"/>"));
        assert!(denied_contents.contains("<deny send_destination=\"org.freedesktop.secrets\"/>"));
        assert!(denied_contents.contains("<deny own=\"org.gnome.keyring\"/>"));
        assert!(denied_contents.contains("<deny send_destination=\"org.gnome.keyring\"/>"));
        assert!(denied.0.write_at(b"<busconfig/>", 0).is_err());
        assert!(denied.0.set_len(0).is_err());

        let allowed = ProtectedBusConfiguration::new_with_policy(
            Some(Path::new("/trusted/session.conf")),
            BusPolicyOptions {
                deny_keyring: false,
            },
        )
        .unwrap();
        let allowed_contents = std::fs::read_to_string(allowed.path()).unwrap();
        assert!(allowed_contents.contains("send_member=\"UpdateActivationEnvironment\""));
        assert!(!allowed_contents.contains("org.freedesktop.secrets"));
        assert!(!allowed_contents.contains("org.gnome.keyring"));
        assert!(allowed.0.write_at(b"<busconfig/>", 0).is_err());
        assert!(allowed.0.set_len(0).is_err());
    }

    #[test]
    fn a_daemon_inherits_no_loader_or_activation_overrides() {
        for &(name, _) in seeddesk_core::desktop_protocol::SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT {
            if name == seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT {
                continue;
            }
            assert!(
                !daemon_environment_name(OsStr::new(name)),
                "locale parameter {name} reached daemon activation"
            );
        }
        for name in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "GCONV_PATH",
            "GLIBC_TUNABLES",
            "GTK_PATH",
            "DBUS_SESSION_BUS_ADDRESS",
            "SEEDDESK_DESKTOP_REQUEST",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
        ] {
            assert!(!daemon_environment_name(OsStr::new(name)), "{name}");
        }
        for name in [
            "HOME",
            "XDG_RUNTIME_DIR",
            "WAYLAND_DISPLAY",
            "SEEDDESK_RUNTIME_LAYOUT",
            seeddesk_core::session_control::NOTIFY_SOCKET_ENV,
            seeddesk_core::desktop_protocol::IDLE_INHIBITOR_BROKER_ENV,
            seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT,
            seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT,
        ] {
            assert!(daemon_environment_name(OsStr::new(name)), "{name}");
        }
        let mut command = Command::new("/unused");
        command.env("LD_PRELOAD", "untrusted");
        clear_daemon_environment(&mut command);
        assert!(!command
            .get_envs()
            .any(|(name, value)| name == "LD_PRELOAD" && value.is_some()));
    }

    struct RegistrationHarness {
        _directory: tempfile::TempDir,
        bus: crate::SessionBus,
        clock: &'static seeddesk_core::clock::harness::HarnessClock,
        relay: PathBuf,
        uid: u32,
        listener: std::os::fd::OwnedFd,
    }

    impl RegistrationHarness {
        #[track_caller]
        fn start() -> Self {
            let directory = crate::tests::bus_test_directory();
            std::fs::set_permissions(
                directory.path(),
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
            )
            .unwrap();
            let configuration = crate::tests::bus_configuration(directory.path());
            let bus =
                crate::SessionBus::start(Some(&configuration), Some(directory.path())).unwrap();
            let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
            let relay = directory.path().join("desktop-service");
            // SAFETY: getuid reads this test account only.
            let uid = unsafe { libc::getuid() };
            let listener = seeddesk_core::desktop_service::bind_listener(&relay, uid).unwrap();
            Self {
                _directory: directory,
                bus,
                clock,
                relay,
                uid,
                listener,
            }
        }

        fn spawn_with(
            &self,
            backoffs: &'static [Duration],
            attempts: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
        ) -> std::thread::JoinHandle<EndpointRegistration> {
            let bus_socket = self.bus.socket.clone();
            let relay_path = self.relay.clone();
            std::thread::spawn(move || {
                register_endpoint_retrying(
                    || {
                        if let Some(counter) = &attempts {
                            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        register_endpoint_at(&relay_path, &bus_socket, Duration::from_secs(2))
                    },
                    backoffs,
                    wait_for_registration_retry,
                )
            })
        }

        #[track_caller]
        fn reply_and_close(&self, body: &[u8]) {
            use seeddesk_core::desktop_service::{accept_call, answer_call, shutdown_call};
            let call = accept_call(&self.listener, self.uid).unwrap();
            assert!(call.register_launch_bus && call.descriptor.is_some());
            answer_call(&call.connection, body).unwrap();
            shutdown_call(&call.connection);
        }

        #[track_caller]
        fn single_refusal(&self, body: &[u8]) -> String {
            let holder = self.spawn_with(REGISTRATION_RETRY_BACKOFFS, None);
            self.reply_and_close(body);
            let outcome = holder.join().unwrap();
            format!(
                "{:#}",
                crate::resolve_endpoint_registration(true, outcome).unwrap_err()
            )
        }
    }

    impl Drop for RegistrationHarness {
        fn drop(&mut self) {
            self.bus.stop();
        }
    }

    #[track_caller]
    fn busy_answer_body() -> Vec<u8> {
        use seeddesk_core::desktop_service::launch_bus::{
            LaunchBusAnswer, LaunchBusRefusal, LaunchBusRefusalKind,
        };
        LaunchBusAnswer::Busy(
            LaunchBusRefusal::new(
                LaunchBusRefusalKind::Busy,
                LaunchBusRefusalKind::Busy.default_reason(),
            )
            .unwrap(),
        )
        .encode()
        .unwrap()
    }

    #[test]
    fn busy_bus_registration_retries_on_behaviour_clock_and_succeeds() {
        use seeddesk_core::desktop_service::{accept_call, answer_call};
        seeddesk_test_seal::seal_test!();
        let harness = RegistrationHarness::start();
        let holder = harness.spawn_with(REGISTRATION_RETRY_BACKOFFS, None);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        let busy_body = busy_answer_body();

        harness.reply_and_close(&busy_body);
        assert!(harness
            .clock
            .still_waiting_on(REGISTRATION_RETRY_BACKOFF, &bound));
        harness
            .clock
            .advance(REGISTRATION_RETRY_BACKOFFS[0] - Duration::from_millis(1));
        assert!(harness
            .clock
            .still_waiting_on(REGISTRATION_RETRY_BACKOFF, &bound));
        harness.clock.advance(Duration::from_millis(1));

        harness.reply_and_close(&busy_body);
        assert!(harness
            .clock
            .still_waiting_on(REGISTRATION_RETRY_BACKOFF, &bound));
        harness.clock.advance(REGISTRATION_RETRY_BACKOFFS[1]);

        // Keep the control connection live until the holder finishes.
        let call3 = accept_call(&harness.listener, harness.uid).unwrap();
        assert!(call3.register_launch_bus && call3.descriptor.is_some());
        answer_call(&call3.connection, b"registered").unwrap();

        let outcome = holder.join().unwrap();
        assert!(
            matches!(outcome, EndpointRegistration::Registered(_)),
            "expected transient busy refusals to retry and succeed, got {outcome:?}"
        );
        let lease = crate::resolve_endpoint_registration(true, outcome).unwrap();
        assert!(lease.is_some());
        drop(lease);
        drop(call3);
    }

    #[test]
    fn permanent_and_exhausted_busy_bus_refusals_report_actual_reason_without_open_files_guess() {
        use seeddesk_core::desktop_service::launch_bus::{
            LaunchBusAnswer, LaunchBusRefusal, LaunchBusRefusalKind,
        };
        seeddesk_test_seal::seal_test!();
        let harness = RegistrationHarness::start();

        let verification_body = LaunchBusAnswer::Refused(
            LaunchBusRefusal::new(
                LaunchBusRefusalKind::VerificationFailed,
                "the private bus identity did not match the registration",
            )
            .unwrap(),
        )
        .encode()
        .unwrap();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let holder = harness.spawn_with(REGISTRATION_RETRY_BACKOFFS, Some(attempts.clone()));
        harness.reply_and_close(&verification_body);
        let outcome = holder.join().unwrap();
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        let error = crate::resolve_endpoint_registration(true, outcome)
            .expect_err("permanent refusal must fail a cooperating launch");
        let message = format!("{error:#}");
        assert!(
            message.contains("the private bus identity did not match the registration"),
            "{message}"
        );
        assert!(
            !message.to_lowercase().contains("open files")
                && !message.to_lowercase().contains("close some windows"),
            "verification refusal must not guess open-files exhaustion: {message}"
        );

        let message = harness.single_refusal(b"unverified");
        assert!(
            message.contains("SeedDesk could not verify the private bus connection"),
            "{message}"
        );
        assert!(!message.to_lowercase().contains("open files"), "{message}");

        let descriptors_body = LaunchBusAnswer::Refused(
            LaunchBusRefusal::new(
                LaunchBusRefusalKind::DescriptorsExhausted,
                LaunchBusRefusalKind::DescriptorsExhausted.default_reason(),
            )
            .unwrap(),
        )
        .encode()
        .unwrap();
        let message = harness.single_refusal(&descriptors_body);
        assert!(
            message.contains("SeedDesk has no free file descriptors left")
                && message.contains("Close some windows"),
            "{message}"
        );

        let busy_body = busy_answer_body();
        static SHORT_SCHEDULE: [Duration; 2] =
            [Duration::from_millis(10), Duration::from_millis(20)];
        let holder = harness.spawn_with(&SHORT_SCHEDULE, None);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        for delay in SHORT_SCHEDULE {
            harness.reply_and_close(&busy_body);
            assert!(harness
                .clock
                .still_waiting_on(REGISTRATION_RETRY_BACKOFF, &bound));
            harness.clock.advance(delay);
        }
        harness.reply_and_close(&busy_body);
        let outcome = holder.join().unwrap();
        assert!(
            matches!(
                outcome,
                EndpointRegistration::BusyExhausted { attempts: 3, .. }
            ),
            "{outcome:?}"
        );
        // Standalone launches without cooperation still tolerate registration refusal.
        let standalone = crate::resolve_endpoint_registration(
            false,
            EndpointRegistration::Refused(
                LaunchBusRefusal::new(
                    LaunchBusRefusalKind::VerificationFailed,
                    "standalone refusal",
                )
                .unwrap(),
            ),
        )
        .unwrap();
        assert!(standalone.is_none());

        let message = format!(
            "{:#}",
            crate::resolve_endpoint_registration(true, outcome).unwrap_err()
        );
        assert!(
            message.contains("too many programs are starting at once")
                && message.contains("Wait a moment and try again"),
            "{message}"
        );
        assert!(!message.to_lowercase().contains("open files"), "{message}");
    }
}
