//! Keeps one application's private session bus alive for everything that
//! application starts.
//!
//! `dbus-run-session` ties the daemon to the one program it was asked to run.
//! That is too short for a desktop launch: a browser opened from a terminal,
//! or a viewer opened from a file manager, inherits the bus and can remain in
//! use after the original launcher exits. This holder starts the daemon in the
//! launch's own environment and mount namespace, starts the declared program
//! beside it. The bus and the services it activates stand in a process group
//! of their own; after the declared program exits, the holder retires the bus
//! only when no independently launched process still carries its address.
//! The SeedDesk service control group is the final lifetime boundary, so a
//! surviving client and its bus are both taken down when the desktop session
//! itself ends.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileTypeExt, MetadataExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::build_identity::build_id;
use seeddesk_tool_sandbox::file_type::{self, MAX_DESKTOP_ENTRY_BYTES};

// This executable compiles some of the generation's fault-injection modules
// itself, so it declares the feature as the generation does.
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-private-bus/fault-injection");

use seeddesk_desktop_applications::activation_recipient;
#[allow(dead_code)] // Observation decoding belongs to the generation.
use seeddesk_desktop_applications::application_handoff;
#[allow(dead_code)] // Identity production belongs to the generation.
use seeddesk_desktop_applications::application_open;
#[allow(dead_code)] // Manifest production belongs to the generation's helper.
use seeddesk_desktop_applications::file_view;
#[cfg(feature = "fault-injection")]
pub mod headless_bus_client;
#[allow(dead_code)] // Payload creation belongs to the generation.
use seeddesk_desktop_applications::native_application_payload;
pub mod service_relay_launcher;
pub mod session_bus_contract;
pub mod session_bus_gio;
pub mod terminal_launcher;
// Encoding and launch-slot declarations are generation APIs, unused by this
// executable's receiving side.
#[allow(dead_code)]
use seeddesk_desktop_applications::dbus_activation_payload;

#[cfg(test)]
mod dbus_activation_payload_tests;

mod app_sandbox_bus;
pub mod application_cooperation;
pub mod application_cooperation_domains;
pub mod application_cooperation_host;
pub mod application_cooperation_startup;
pub mod document_services;
pub mod media_relay;
mod program_files;
mod sandbox_network_rules;
pub use seeddesk_portal_contract::media_relay_names;
pub mod media_relay_runtime;

use document_services::DOCUMENT_SERVICES_ARGUMENT;
use session_bus_contract::{
    APP_SANDBOX_ARGUMENT_PREFIX, COOPERATION_DISABLED_ARGUMENT,
    COOPERATION_REGISTRY_ARGUMENT_PREFIX, DBUS_ACTIVATE_ARGUMENT, DBUS_ACTIVATE_PAYLOAD_ARGUMENT,
    DENY_KEYRING_ARGUMENT, DESKTOP_ENTRY_DBUS_OPEN_PREFIX, INSTALLED_PROGRAM_ARGUMENT,
    OPEN_RESOURCE_ARGUMENT, REQUIRE_BUS_REGISTRATION_ARGUMENT,
    SANDBOX_CONFIGURATION_ARGUMENT_PREFIX, SANDBOX_INTERNET_ARGUMENT, SEEDDESK_ASSOCIATION_PREFIX,
    SEEDDESK_ASSOCIATION_SUFFIX, SESSION_SERVICES_ARGUMENT, SOCKET_DIRECTORY_ARGUMENT_PREFIX,
    SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX,
};

// The holder reuses the desktop's tested wire implementation for two bus
// methods. Most of that deliberately broader implementation is unused here.
pub use seeddesk_core::dbus;

use dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

const BUILD_ID_ARGUMENT: &str = "--seeddesk-build-id";
const CONFIGURATION_PREFIX: &str = "--config-file=";
const DBUS_DAEMON_PATH: &str = "/usr/bin/dbus-daemon";
const XDG_MIME_PATH: &str = "/usr/bin/xdg-mime";
const XDG_OPEN_PATH: &str = "/usr/bin/xdg-open";
const SESSION_BUS_ADDRESS_ENVIRONMENT: &str = "DBUS_SESSION_BUS_ADDRESS";
const XDG_ACTIVATION_TOKEN_ENVIRONMENT: &str = "XDG_ACTIVATION_TOKEN";
const DESKTOP_STARTUP_ID_ENVIRONMENT: &str = "DESKTOP_STARTUP_ID";
/// The path a process behind the holder can use to invoke its exact holder's
/// internal resource-opening mode on the same private session bus.
const OPEN_HELPER_ENVIRONMENT: &str = "SEEDDESK_OPEN_HELPER";
/// Tells the toolkit's resource opener that this holder's resource-opening
/// mode reports why an open failed over a socket it is handed; an opener
/// that does not see it hands no socket over.
const OPEN_HELPER_REPORT_ENVIRONMENT: &str = "SEEDDESK_OPEN_HELPER_REPORT";
/// Names the descriptor that report socket arrived at, which is above
/// standard input, output and error.
const OPEN_REPORT_FD_ENVIRONMENT: &str = "SEEDDESK_OPEN_REPORT_FD";
/// SOCK_SEQPACKET record format: version byte, OPEN_REPORT_OPENED or OPEN_REPORT_FAILED, then UTF-8
/// failure reason up to OPEN_REPORT_MAX_BYTES; must stay in sync with the toolkit's open_file.
const OPEN_REPORT_VERSION: u8 = 1;
const OPEN_REPORT_OPENED: u8 = 0;
const OPEN_REPORT_FAILED: u8 = 1;
const OPEN_REPORT_MAX_BYTES: usize = 16 * 1024;
const APPLICATION_INTERFACE: &str = "org.freedesktop.Application";
const MAX_ACTIVATION_TOKEN_BYTES: usize = 512;
const MAX_OPEN_RESOURCE_BYTES: usize = 4096;
#[cfg(test)]
const TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT: &str = "SEEDDESK_TEST_BUS_ADDRESS_OVERRIDE";
const BUS_START_TIMEOUT: Duration = Duration::from_secs(2);
/// Waits for the private bus daemon to print its address.
const BUS_START: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.session_bus_start");
const ADDRESS_ABSENCE_GRACE: Duration = Duration::from_secs(2);
/// Grace period while neither a holder nor stable absence can be established before reporting an
/// uninspectable live bus; proven applications may retain a bus indefinitely.
const ADDRESS_OBSERVATION_FAILURE_GRACE: Duration = Duration::from_secs(20);
const ADDRESS_SCAN_INTERVAL: Duration = Duration::from_millis(100);
const BUS_STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Waits for the private bus daemon's process group to exit.
const BUS_STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.session_bus_stop");
const MAX_BUS_ADDRESS_BYTES: usize = 4096;
/// An ordinary desktop session cannot have this many live private buses. The
/// bound makes looking for an already-running D-Bus application fixed work
/// even if the rendezvous directory has been filled with unrelated sockets.
const MAX_EXISTING_APPLICATION_BUSES: usize = 256;

#[derive(Clone, Copy)]
struct AddressWaitPolicy {
    absence_grace: Duration,
    observation_failure_grace: Duration,
    scan_interval: Duration,
}

const ADDRESS_WAIT_POLICY: AddressWaitPolicy = AddressWaitPolicy {
    absence_grace: ADDRESS_ABSENCE_GRACE,
    observation_failure_grace: ADDRESS_OBSERVATION_FAILURE_GRACE,
    scan_interval: ADDRESS_SCAN_INTERVAL,
};

pub mod autostart_launch;
pub mod screen_reader_supervisor;

#[cfg(test)]
mod session_bus_lifetime_tests;

pub fn run(dispatch: impl Fn(HelperStage, &[OsString]) -> bool) {
    let export_arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if export_arguments
        .first()
        .is_some_and(|argument| argument == seeddesk_core::activation_exports::EXEC_ARGUMENT)
    {
        if let Err(error) = seeddesk_core::activation_exports::execute_request(&export_arguments) {
            eprintln!("The session helper could not start: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // Started by a holder in a sandbox's namespaces, with nothing else to do.
    if export_arguments
        .first()
        .is_some_and(|argument| argument == app_sandbox_bus::SANDBOX_NETWORK_RULES_ARGUMENT)
    {
        std::process::exit(sandbox_network_rules::run_helper());
    }

    if let Err(error) = service_relay_launcher::wait_for_admission() {
        eprintln!("SeedDesk could not start the program: {error:#}");
        std::process::exit(1);
    }
    if env::args_os().nth(1).as_deref()
        == Some(OsStr::new(seeddesk_core::cooperation_host::HOST_ARGUMENT))
    {
        if let Err(error) = application_cooperation_host::run_inherited() {
            eprintln!("cooperation_host_ended: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "fault-injection")]
    if env::args_os().nth(1).as_deref() == Some(OsStr::new(headless_bus_client::ARGUMENT)) {
        let result = env::args_os()
            .nth(2)
            .context("missing bus control socket")
            .and_then(|path| headless_bus_client::run(Path::new(&path)));
        if let Err(error) = result {
            eprintln!("Headless bus client failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if dispatch(HelperStage::Early, &[]) {
        return;
    }
    // Reached under the default-terminal launcher's own name, which is how a
    // program that never heard of SeedDesk asks for a terminal.
    if terminal_launcher::invoked_as(env::args_os().next().as_deref()) {
        terminal_launcher::run(&env::args_os().skip(1).collect::<Vec<_>>());
    }
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    if matches!(
        arguments.first().and_then(|argument| argument.to_str()),
        Some(terminal_launcher::TERMINAL_EXEC_ARGUMENT)
    ) {
        terminal_launcher::run(&arguments[1..]);
    }
    if dispatch(HelperStage::AfterTerminal, &arguments) {
        return;
    }
    if matches!(arguments.as_slice(), [argument] if argument == screen_reader_supervisor::ARGUMENT)
    {
        if let Err(error) = screen_reader_supervisor::run() {
            eprintln!("The screen reader stopped: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(arguments.as_slice(), [argument] if argument == BUILD_ID_ARGUMENT) {
        println!("{}", build_id());
        return;
    }
    if arguments
        .first()
        .is_some_and(|arg| arg == autostart_launch::ARGUMENT)
    {
        let result = (|| -> Result<()> {
            let [_, plan] = arguments.as_slice() else {
                bail!("missing startup launch description");
            };
            let plan: autostart_launch::Launch = serde_json::from_slice(plan.as_bytes())?;
            env::remove_var("XDG_ACTIVATION_TOKEN");
            env::remove_var("DESKTOP_STARTUP_ID");
            autostart_launch::run(&plan, |name| {
                let path = dbus_application_object_path(name);
                deliver_dbus_application_call_on_bus(
                    name,
                    &path,
                    "Activate",
                    vec![activation_platform_data(None, None)],
                    false,
                    Some(&plan.report),
                )
            })
        })();
        if let Err(error) = result {
            eprintln!("SeedDesk startup failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(
        arguments.first().and_then(|argument| argument.to_str()),
        Some(DBUS_ACTIVATE_PAYLOAD_ARGUMENT)
    ) {
        if activate_dbus_application_payload(&arguments[1..]).is_err() {
            // D-Bus errors and decoder errors may carry application content.
            eprintln!("SeedDesk could not activate that application. Check its installation and try again.");
            std::process::exit(1);
        }
        return;
    }
    if matches!(
        arguments.first().and_then(|argument| argument.to_str()),
        Some(DBUS_ACTIVATE_ARGUMENT)
    ) {
        if let Err(error) = activate_dbus_application(&arguments[1..]) {
            eprintln!("SeedDesk application activation failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(
        arguments.first().and_then(|argument| argument.to_str()),
        Some(OPEN_RESOURCE_ARGUMENT)
    ) {
        // Taken before anything is resolved or started, so that no handler
        // this open starts inherits the socket.
        let report = take_open_report();
        if let Err(error) = open_resource(&arguments[1..]) {
            // The report carries the reason alone, for the window that asked
            // to say in its own words what could not be opened.
            let reason = format!("{error:#}");
            if let Some(report) = &report {
                send_open_report(report, Some(&reason));
            }
            eprintln!("SeedDesk could not open that resource: {reason}");
            std::process::exit(4);
        }
        if let Some(report) = &report {
            send_open_report(report, None);
        }
        return;
    }
    match holder_arguments(&arguments).and_then(|arguments| {
        let activation = take_launch_activation();
        let disabled = arguments.cooperation_disabled || cooperation_disabled();
        let inherited_registry =
            env::var_os(seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT);
        let registry = application_cooperation::load_for_launch(
            arguments.cooperation_registry.map(Path::new),
            inherited_registry.as_deref().map(Path::new),
            disabled,
        )?;
        if let Some(path) = arguments.cooperation_registry {
            env::set_var(
                seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT,
                path,
            );
        }
        if disabled {
            env::set_var(
                seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT,
                "1",
            );
        }
        let sandbox = arguments
            .app_sandbox
            .map(|directory| {
                app_sandbox_bus::SandboxBus::new(
                    Path::new(directory),
                    arguments.socket_directory.map(Path::new),
                    arguments.sandbox_configuration.map(Path::new),
                    arguments.deny_keyring,
                    arguments.sandbox_internet,
                )
            })
            .transpose()
            .context("prepare the sandboxed application's bus")?;
        hold_session_bus_configured(
            arguments.configuration.map(Path::new),
            arguments.socket_directory.map(Path::new),
            arguments.document_services,
            arguments.session_services,
            service_relay_launcher::BusPolicyOptions {
                deny_keyring: arguments.deny_keyring,
            },
            arguments.program,
            activation,
            registry,
            LaunchBus {
                require_registration: arguments.require_bus_registration,
                sandbox,
            },
        )
        .map(|status| {
            (
                arguments.successful_program_exit,
                arguments.installed_program,
                status,
            )
        })
    }) {
        Ok((successful_program_exit, _, status))
            if program_status_succeeded(status, successful_program_exit) => {}
        Ok((_, installed_program, status)) => {
            match installed_program_chosen_status(status, installed_program) {
                Some(code) => eprintln!(
                    "The installed program ended with exit status {code}, which it chose itself; SeedDesk records no crash for it."
                ),
                None => exit_like(status),
            }
        }
        Err(error) => {
            eprintln!("SeedDesk session bus holder failed: {error:#}");
            std::process::exit(1);
        }
    }
}

#[derive(Default)]
struct LaunchActivation {
    token: Option<OsString>,
    startup_id: Option<OsString>,
}

/// Clear one-use launch tokens before starting the bus so auto-started services never inherit them.
fn take_launch_activation() -> LaunchActivation {
    let activation = LaunchActivation {
        token: env::var(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
            .ok()
            .filter(|value| valid_activation_token(value))
            .map(OsString::from),
        startup_id: env::var(DESKTOP_STARTUP_ID_ENVIRONMENT)
            .ok()
            .filter(|value| valid_activation_token(value))
            .map(OsString::from),
    };
    env::remove_var(XDG_ACTIVATION_TOKEN_ENVIRONMENT);
    env::remove_var(DESKTOP_STARTUP_ID_ENVIRONMENT);
    activation
}

#[derive(Debug, PartialEq, Eq)]
struct HolderArguments<'a> {
    configuration: Option<&'a OsStr>,
    socket_directory: Option<&'a OsStr>,
    document_services: bool,
    session_services: bool,
    deny_keyring: bool,
    cooperation_registry: Option<&'a OsStr>,
    cooperation_disabled: bool,
    successful_program_exit: Option<i32>,
    /// The program is an installed one SeedDesk did not build.
    installed_program: bool,
    sandbox_configuration: Option<&'a OsStr>,
    app_sandbox: Option<&'a OsStr>,
    sandbox_internet: bool,
    require_bus_registration: bool,
    program: &'a [OsString],
}

fn holder_arguments(arguments: &[OsString]) -> Result<HolderArguments<'_>> {
    let separator = arguments
        .iter()
        .position(|argument| argument == "--")
        .context("the session bus holder argument separator is missing")?;
    let program = arguments
        .get(separator + 1..)
        .filter(|program| !program.is_empty())
        .context("the program behind the private session bus is missing")?;
    let mut configuration = None;
    let mut socket_directory = None;
    let mut document_services = false;
    let mut session_services = false;
    let mut deny_keyring = false;
    let mut cooperation_registry = None;
    let mut cooperation_disabled = false;
    let mut successful_program_exit = None;
    let mut installed_program = false;
    let mut sandbox_configuration = None;
    let mut app_sandbox = None;
    let mut sandbox_internet = false;
    let mut require_bus_registration = false;
    for argument in &arguments[..separator] {
        let argument = argument
            .to_str()
            .context("a session bus holder option is not UTF-8")?;
        if let Some(path) = argument.strip_prefix(CONFIGURATION_PREFIX) {
            if path.is_empty() || configuration.replace(OsStr::new(path)).is_some() {
                bail!("the session bus configuration is missing or repeated");
            }
            continue;
        }
        if let Some(path) = argument.strip_prefix(SOCKET_DIRECTORY_ARGUMENT_PREFIX) {
            if !Path::new(path).is_absolute()
                || socket_directory.replace(OsStr::new(path)).is_some()
            {
                bail!("the private bus socket directory is invalid or repeated");
            }
            continue;
        }
        if argument == DOCUMENT_SERVICES_ARGUMENT {
            if std::mem::replace(&mut document_services, true) {
                bail!("the document-service option is repeated");
            }
            continue;
        }
        if argument == SESSION_SERVICES_ARGUMENT {
            if std::mem::replace(&mut session_services, true) {
                bail!("the session-service option is repeated");
            }
            continue;
        }
        if argument == DENY_KEYRING_ARGUMENT {
            if std::mem::replace(&mut deny_keyring, true) {
                bail!("the deny-keyring option is repeated");
            }
            continue;
        }
        if let Some(path) = argument.strip_prefix(COOPERATION_REGISTRY_ARGUMENT_PREFIX) {
            if !Path::new(path).is_absolute()
                || cooperation_registry.replace(OsStr::new(path)).is_some()
            {
                bail!("the cooperation declaration path is invalid or repeated");
            }
            continue;
        }
        if argument == COOPERATION_DISABLED_ARGUMENT {
            if std::mem::replace(&mut cooperation_disabled, true) {
                bail!("the separate-instance cooperation option is repeated");
            }
            continue;
        }
        if let Some(path) = argument.strip_prefix(SANDBOX_CONFIGURATION_ARGUMENT_PREFIX) {
            if !Path::new(path).is_absolute()
                || sandbox_configuration.replace(OsStr::new(path)).is_some()
            {
                bail!("the sandbox bus configuration is invalid or repeated");
            }
            continue;
        }
        if let Some(path) = argument.strip_prefix(APP_SANDBOX_ARGUMENT_PREFIX) {
            if !Path::new(path).is_absolute() || app_sandbox.replace(OsStr::new(path)).is_some() {
                bail!("the application sandbox folder is invalid or repeated");
            }
            continue;
        }
        if argument == SANDBOX_INTERNET_ARGUMENT {
            if std::mem::replace(&mut sandbox_internet, true) {
                bail!("the sandbox internet option is repeated");
            }
            continue;
        }
        if argument == REQUIRE_BUS_REGISTRATION_ARGUMENT {
            if std::mem::replace(&mut require_bus_registration, true) {
                bail!("the bus registration option is repeated");
            }
            continue;
        }
        if argument == INSTALLED_PROGRAM_ARGUMENT {
            if std::mem::replace(&mut installed_program, true) {
                bail!("the installed-program option is repeated");
            }
            continue;
        }
        if let Some(code) = argument.strip_prefix(SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX) {
            let code = code
                .parse::<i32>()
                .ok()
                .filter(|code| (1..=255).contains(code))
                .context("the successful program exit code is invalid")?;
            if successful_program_exit.replace(code).is_some() {
                bail!("the successful program exit code is repeated");
            }
            continue;
        }
        bail!("the session bus holder received an unknown option");
    }
    if document_services && configuration.is_none() {
        bail!("document services require the desktop's bus configuration");
    }
    if session_services && configuration.is_none() {
        bail!("session services require the desktop's bus configuration");
    }
    if sandbox_internet && app_sandbox.is_none() {
        bail!("only a sandboxed application's network is connected by its holder");
    }
    if app_sandbox.is_some() {
        // The sandbox's bus is registered with the broker, which mediates its
        // documents, and it never cooperates with other launches.
        if !require_bus_registration || !cooperation_disabled || cooperation_registry.is_some() {
            bail!("a sandboxed application's bus must be registered and must not cooperate");
        }
        if sandbox_configuration.is_none() || socket_directory.is_none() {
            bail!("a sandboxed application's bus requires its configuration and proxy folder");
        }
    }
    Ok(HolderArguments {
        configuration,
        socket_directory,
        document_services,
        session_services,
        deny_keyring,
        cooperation_registry,
        cooperation_disabled,
        successful_program_exit,
        installed_program,
        sandbox_configuration,
        app_sandbox,
        sandbox_internet,
        require_bus_registration,
        program,
    })
}

#[derive(Default)]
struct LaunchBus {
    require_registration: bool,
    /// The program runs in an application sandbox and reaches the bus only
    /// through a sandboxed proxy.
    sandbox: Option<app_sandbox_bus::SandboxBus>,
}

/// Record installed program exit codes (e.g. toolkit 255) without failing the holder, but still
/// propagate signals.
fn installed_program_chosen_status(status: ExitStatus, installed_program: bool) -> Option<i32> {
    if installed_program {
        status.code()
    } else {
        None
    }
}

fn program_status_succeeded(status: ExitStatus, successful_program_exit: Option<i32>) -> bool {
    status.success()
        || status
            .code()
            .is_some_and(|code| Some(code) == successful_program_exit)
}

/// Run one program on a private bus without making the bus that program's
/// child-lifetime resource.
#[cfg(test)]
fn hold_session_bus(
    configuration: Option<&Path>,
    socket_directory: Option<&Path>,
    with_document_services: bool,
    with_session_services: bool,
    program: &[OsString],
    activation: LaunchActivation,
) -> Result<ExitStatus> {
    hold_session_bus_configured(
        configuration,
        socket_directory,
        with_document_services,
        with_session_services,
        service_relay_launcher::BusPolicyOptions::default(),
        program,
        activation,
        None,
        LaunchBus::default(),
    )
}

pub(crate) fn resolve_endpoint_registration(
    require_registration: bool,
    registration: service_relay_launcher::EndpointRegistration,
) -> Result<Option<seeddesk_core::desktop_service::LaunchBusRegistration>> {
    if let Some(note) = registration.diagnostic_note() {
        eprintln!("private_bus_registration_unavailable: {note}");
    }
    match registration {
        service_relay_launcher::EndpointRegistration::Registered(lease) => Ok(Some(lease)),
        other if require_registration => bail!(
            "{}",
            other
                .user_error_message()
                .expect("non-registered outcome has a user error message")
        ),
        _ => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
fn hold_session_bus_configured(
    configuration: Option<&Path>,
    socket_directory: Option<&Path>,
    with_document_services: bool,
    with_session_services: bool,
    policy: service_relay_launcher::BusPolicyOptions,
    program: &[OsString],
    activation: LaunchActivation,
    cooperation_registry: Option<seeddesk_core::application_cooperation::CooperationRegistry>,
    launch_bus: LaunchBus,
) -> Result<ExitStatus> {
    // Use /proc/<pid>/exe so descendants resolve this exact holder binary without PATH lookup.
    let open_helper = format!("/proc/{}/exe", std::process::id());
    env::set_var(OPEN_HELPER_ENVIRONMENT, &open_helper);
    env::set_var(OPEN_HELPER_REPORT_ENVIRONMENT, "1");
    let sandbox = launch_bus.sandbox;
    let mut bus = match &sandbox {
        // The daemon listens, and keeps its runtime folder, where the sandbox
        // cannot reach, on a configuration that starts only the desktop's
        // own services.
        Some(sandbox) => SessionBus::start_with_environment(
            Some(sandbox.configuration()),
            Some(&sandbox.daemon_socket_directory()),
            policy,
            &sandbox.daemon_environment(),
        )?,
        None => SessionBus::start_with_policy(configuration, socket_directory, policy)?,
    };
    // The original daemon is registered before any untrusted client starts.
    // A legacy or standalone invocation remains usable without acquiring
    // broker-authenticated service authority.
    let original_domain_registered =
        service_relay_launcher::register_original_domain().unwrap_or(false);
    let registered_bus = resolve_endpoint_registration(
        launch_bus.require_registration || cooperation_registry.is_some(),
        service_relay_launcher::register_endpoint_with_retries(&bus.socket),
    )?;
    if with_document_services {
        // Preactivate before launching the app so it cannot squat document-service names and
        // intercept host FDs.
        document_services::preactivate(
            &bus.socket,
            // SAFETY: getuid always succeeds and reads no memory.
            unsafe { libc::getuid() },
            bus.process_group,
        )
        .context("prepare document access on the private application bus")?;
    }
    if with_session_services {
        let root = configuration
            .and_then(Path::parent)
            .context("the session-service declaration has no runtime directory")?;
        document_services::preactivate_named(
            &bus.socket,
            // SAFETY: getuid only reads this process's identity.
            unsafe { libc::getuid() },
            bus.process_group,
            &[
                (
                    "org.gnome.SessionManager",
                    root.join("session-manager").as_path(),
                ),
                ("org.freedesktop.ScreenSaver", root.join("portal").as_path()),
            ],
        )
        .context("prepare session integration on the private application bus")?;
    }
    let cooperation = if registered_bus.is_some() {
        cooperation_registry
            .map(|registry| {
                let path =
                    env::var_os(seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT)
                        .context("the cooperation declaration lost its immutable path")?;
                let connected = seeddesk_core::unix_socket::connect_with_timeout(
                    &bus.socket,
                    BUS_START_TIMEOUT,
                )?;
                let descriptor = OwnedFd::from(connected);
                let (stream, observer) = seeddesk_core::cooperation_host::launch_stream(
                    &registry,
                    Path::new(&path),
                    &descriptor,
                )?;
                let stream = std::sync::Arc::new(seeddesk_core::socket_end::EndOnDrop::new(stream));
                bus.non_owning_observers.push(AuthenticatedObserver::pin(
                    observer,
                    std::sync::Arc::downgrade(&stream),
                )?);
                Ok::<_, anyhow::Error>(stream)
            })
            .transpose()
            .context("prepare application cooperation before program startup")?
    } else {
        None
    };
    // Start proxy after preactivation so unverified services are never reachable through it.
    let mut proxy = sandbox
        .as_ref()
        .map(|sandbox| {
            ensure!(
                root_payload_arguments(program).is_none()
                    && root_open_arguments(program).is_none()
                    && native_application_payload::root_arguments(program).is_none(),
                "a sandboxed application cannot run a holder mode"
            );
            sandbox.start_proxy(&bus.address)
        })
        .transpose()
        .context("prepare the sandboxed application's bus proxy")?;
    let program_bus_address = proxy
        .as_ref()
        .map_or_else(|| bus.address.clone(), |proxy| proxy.address().to_owned());
    if root_payload_arguments(program).is_some() || root_open_arguments(program).is_some() {
        // This exact declared self mode executes before any client program.
        // Only the broker-started holder root retains original-daemon proof;
        // an ordinary spawned copy never inherits that authority.
        let endpoint = seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
        run_root_payload_program(
            &bus,
            program,
            activation,
            original_domain_registered,
            &endpoint,
        )
        // Discard error chain so application replies or decoder failures cannot leak content.
        .map_err(|_| anyhow::anyhow!("the application could not be activated"))?;
        wait_until_address_is_unheld(&mut bus)?;
        drop(cooperation);
        drop(registered_bus);
        bus.stop();
        return Ok(ExitStatus::from_raw(0));
    }
    #[cfg(feature = "fault-injection")]
    if let [executable, argument, control] = program {
        if executable == "/proc/self/exe" && argument == headless_bus_client::ROOT_ARGUMENT {
            ensure!(
                original_domain_registered,
                "the original private bus was not authenticated"
            );
            env::set_var(SESSION_BUS_ADDRESS_ENVIRONMENT, &bus.address);
            headless_bus_client::run(Path::new(control))?;
            drop(cooperation);
            drop(registered_bus);
            bus.stop();
            return Ok(ExitStatus::from_raw(0));
        }
    }
    let native = native_application_payload::root_arguments(program)
        .map(|arguments| {
            ensure!(
                original_domain_registered,
                "the original private bus was not authenticated"
            );
            native_application_payload::Prepared::from_arguments(arguments)
        })
        .transpose()?;
    // Kept for the whole launch: the link this returns names this process,
    // and removing it while the program is still running would take the
    // launcher away from a program that has not asked for a terminal yet.
    let terminal_launcher = terminal_launcher::provide();
    let configure = |launched: &mut Command| {
        launched
            .env(SESSION_BUS_ADDRESS_ENVIRONMENT, &program_bus_address)
            .env(OPEN_HELPER_ENVIRONMENT, open_helper)
            .env(OPEN_HELPER_REPORT_ENVIRONMENT, "1");
        if let Some(provided) = terminal_launcher.as_ref() {
            launched
                .env(
                    "PATH",
                    terminal_launcher::search_path(provided.directory(), env::var_os("PATH")),
                )
                // Compatibility aid for programs reading TERMINAL; points to the launcher rather
                // than a concrete terminal so long-lived processes follow preference changes.
                .env("TERMINAL", provided.program());
        }
        if let Some(token) = &activation.token {
            launched.env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, token);
        }
        if let Some(startup_id) = &activation.startup_id {
            launched.env(DESKTOP_STARTUP_ID_ENVIRONMENT, startup_id);
        }
    };
    // Keeps a sandbox's network rules current while its program runs.
    let mut network_guard = None;
    let mut launched = match &native {
        Some(native) => native.spawn(configure)?,
        None => {
            let mut launched = Command::new(&program[0]);
            launched.args(&program[1..]);
            configure(&mut launched);
            let release = sandbox
                .as_ref()
                .map(|sandbox| sandbox.prepare_program(&mut launched))
                .transpose()?;
            let mut child = launched.spawn().with_context(|| {
                format!(
                    "start the program behind the private session bus ({})",
                    program[0].to_string_lossy()
                )
            })?;
            // The descriptors the sandbox inherits leave this process with
            // the command, so only the sandbox holds their other ends.
            drop(launched);
            if let Some(mut release) = release {
                // Record the sandbox before releasing the child so bus services see its file view.
                match release.record_and_release() {
                    Ok((_, guard)) => network_guard = guard,
                    Err(error) => {
                        // The release ends the program it still holds.
                        drop(release);
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error).context("record the application sandbox");
                    }
                }
            }
            child
        }
    };
    if let Some(native) = &native {
        // spawn's exec-error channel admitted the complete literal argv. This
        // does not acknowledge a visible composer, attachment reads or sending.
        // A short-lived/changed child supplies no positive receipt.
        if let Ok((process, image)) = native.pin_started(launched.id()) {
            let endpoint = seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
            if seeddesk_core::desktop_service::register_principal_relay(
                &endpoint,
                Duration::from_secs(2),
            )
            .unwrap_or(false)
            {
                let _ = observe_application_handoff(
                    &endpoint,
                    &image,
                    process,
                    application_handoff::Outcome::ExecAccepted,
                );
            }
        }
    }
    #[cfg(test)]
    session_bus_lifetime_tests::checkpoint("program-started", Some(launched.id()));
    let status = launched
        .wait()
        .context("wait for the program behind the private session bus")?;
    #[cfg(test)]
    session_bus_lifetime_tests::checkpoint("program-reaped", None);
    // The sandbox has ended: its namespaces go with the guard, and pasta
    // ends on its own once it notices.
    drop(network_guard);
    // Nothing of a sandboxed program outlives its sandbox's process
    // namespace, and the proxy, which is no client of its own, is the
    // program's only way onto the bus.
    if let Some(proxy) = proxy.as_mut() {
        proxy.stop();
    }

    // This fault-only controlled client is the fixture's entire application.
    // Exercise real bus retirement without the address-absence grace policy.
    #[cfg(feature = "fault-injection")]
    if program
        .get(1)
        .is_some_and(|argument| argument == headless_bus_client::ARGUMENT)
    {
        bus.stop();
        return Ok(status);
    }

    // Require stable absence across scans: a just-forked process may be between parent exit and
    // /proc appearance.
    wait_until_address_is_unheld(&mut bus)?;
    drop(cooperation);
    drop(registered_bus);
    bus.stop();
    Ok(status)
}

/// Delivers a Desktop Entry activation on the private session bus; an optional extra argument
/// selects a desktop action or, prefixed with DESKTOP_ENTRY_DBUS_OPEN_PREFIX, a URI for Open.
fn activate_dbus_application(arguments: &[OsString]) -> Result<()> {
    let [service, rest @ ..] = arguments else {
        bail!("the D-Bus application identity is missing");
    };
    let service = service
        .to_str()
        .filter(|service| valid_dbus_application_name(service))
        .context("the D-Bus application identity is invalid")?;
    let (action, open) = dbus_activation_extras(rest)?;

    let token = env::var(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .ok()
        .filter(|token| valid_activation_token(token));
    let startup_id = env::var(DESKTOP_STARTUP_ID_ENVIRONMENT)
        .ok()
        .filter(|value| valid_activation_token(value));
    env::remove_var(XDG_ACTIVATION_TOKEN_ENVIRONMENT);
    env::remove_var(DESKTOP_STARTUP_ID_ENVIRONMENT);

    let path = dbus_application_object_path(service);
    let platform_data = activation_platform_data(token.as_deref(), startup_id.as_deref());
    let (member, body) = if let Some(uri) = open {
        (
            "Open",
            open_application_body(uri.to_owned(), token.as_deref(), startup_id.as_deref()),
        )
    } else if let Some(action) = action {
        (
            "ActivateAction",
            vec![
                Value::Str(action.to_owned()),
                Value::Array {
                    element: "v".to_owned(),
                    items: Vec::new(),
                },
                platform_data,
            ],
        )
    } else {
        ("Activate", vec![platform_data])
    };
    deliver_dbus_application_call(service, &path, member, body)
}

fn payload_activation_arguments(
    arguments: &[OsString],
) -> Result<(&str, dbus_activation_payload::ActivationPayload)> {
    let [service, chunks @ ..] = arguments else {
        bail!("the D-Bus application identity is missing");
    };
    let service = service
        .to_str()
        .filter(|service| valid_dbus_application_name(service))
        .context("the D-Bus application identity is invalid")?;
    if chunks.is_empty() || chunks.len() > dbus_activation_payload::MAX_PAYLOAD_ARGUMENTS {
        bail!("the application activation payload has an invalid argument count");
    }
    let chunks = chunks
        .iter()
        .map(|chunk| chunk.as_bytes())
        .collect::<Vec<_>>();
    Ok((service, dbus_activation_payload::decode_arguments(&chunks)?))
}

/// Activates an approved service recipe on a fresh private bus and holds its lifetime guard so
/// retained targets never reach another launch bus; the generation routes to an authenticated live
/// sender.
fn activate_dbus_application_payload(arguments: &[OsString]) -> Result<()> {
    // SAFETY: getuid reads the current account identity only.
    let endpoint = seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
    activate_dbus_application_payload_at(arguments, &endpoint)
}

// The endpoint is supplied by the native wrapper; tests substitute only the
// transport peer, keeping the entire recipient preflight and delivery path.
fn activate_dbus_application_payload_at(arguments: &[OsString], endpoint: &Path) -> Result<()> {
    // Consume launch tokens even on malformed requests so activated apps never inherit them via
    // env.
    let activation = take_launch_activation();
    let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT)
        .context("the private session bus address is missing")?;
    let socket = unix_socket_from_bus_address(&address)?;
    activate_dbus_application_payload_on_bus(arguments, activation, &socket, endpoint)
}

fn root_payload_arguments(program: &[OsString]) -> Option<&[OsString]> {
    match program {
        [executable, argument, arguments @ ..]
            if executable == "/proc/self/exe" && argument == DBUS_ACTIVATE_PAYLOAD_ARGUMENT =>
        {
            Some(arguments)
        }
        _ => None,
    }
}

fn root_open_arguments(program: &[OsString]) -> Option<&[OsString]> {
    match program {
        [executable, argument, arguments @ ..]
            if executable == "/proc/self/exe" && argument == application_open::ARGUMENT =>
        {
            Some(arguments)
        }
        _ => None,
    }
}

fn run_root_payload_program(
    bus: &SessionBus,
    program: &[OsString],
    activation: LaunchActivation,
    original_domain_registered: bool,
    endpoint: &Path,
) -> Result<()> {
    ensure!(
        original_domain_registered,
        "the original private bus was not authenticated"
    );
    if let Some(arguments) = root_open_arguments(program) {
        let [identity, chunks @ ..] = arguments else {
            bail!("application Open identity is missing");
        };
        let identity = application_open::Identity::decode(identity.as_bytes())?;
        let chunks = chunks
            .iter()
            .map(|chunk| chunk.as_bytes())
            .collect::<Vec<_>>();
        let payload = dbus_activation_payload::decode_arguments(&chunks)?;
        ensure!(
            matches!(
                payload.call,
                dbus_activation_payload::ActivationCall::Open { .. }
            ),
            "application Open mode requires an Open call"
        );
        deliver_application_payload(
            identity.service(),
            payload,
            identity.file_view(),
            activation,
            &bus.socket,
            endpoint,
        )
    } else {
        let arguments =
            root_payload_arguments(program).context("invalid root activation program")?;
        activate_dbus_application_payload_on_bus(arguments, activation, &bus.socket, endpoint)
    }
}

fn activate_dbus_application_payload_on_bus(
    arguments: &[OsString],
    activation: LaunchActivation,
    socket: &Path,
    endpoint: &Path,
) -> Result<()> {
    let (service, payload) = payload_activation_arguments(arguments)?;
    deliver_application_payload(service, payload, None, activation, socket, endpoint)
}

fn deliver_application_payload(
    service: &str,
    payload: dbus_activation_payload::ActivationPayload,
    file_view: Option<&crate::file_view::Reference>,
    activation: LaunchActivation,
    socket: &Path,
    endpoint: &Path,
) -> Result<()> {
    // SAFETY: getuid reads the current account identity only.
    let mut connection = Connection::open(socket, unsafe { libc::getuid() })?;
    let recipient = preflight_payload_recipient(&mut connection, service, endpoint)?;
    let view = file_view
        .map(|reference| crate::file_view::Verified::open(recipient.process, reference))
        .transpose()?;
    let platform_data = activation_platform_data(
        activation.token.as_deref().and_then(OsStr::to_str),
        activation.startup_id.as_deref().and_then(OsStr::to_str),
    );
    let (member, body) = payload.application_call(platform_data)?;
    revalidate_payload_recipient(&mut connection, service, &recipient)?;
    if let Some(view) = &view {
        view.revalidate()?;
    }
    revalidate_payload_recipient(&mut connection, service, &recipient)?;
    let serial = connection.send(
        Message::call(
            &recipient.owner,
            &dbus_application_object_path(service),
            APPLICATION_INTERFACE,
            member,
        )
        .with_body(body),
    )?;
    if matches!(
        payload.call,
        dbus_activation_payload::ActivationCall::Open { .. }
    ) {
        let outcome = match application_answer(&mut connection, serial, &application_answer_bound())
        {
            Ok(Some(reply))
                if reply.sender.as_deref() == Some(recipient.owner.as_str())
                    && reply.kind == crate::dbus::MessageKind::MethodReturn
                    && reply.unix_fd_count() == 0
                    && reply.body.is_empty() =>
            {
                application_handoff::Outcome::Acknowledged
            }
            _ => application_handoff::Outcome::Unconfirmed,
        };
        // Ignore observation failures so a lost receipt never tears down an active recipient's bus.
        let _ = observe_application_handoff(endpoint, &recipient.image, recipient.process, outcome);
    } else {
        // This call's own fresh bus carries one application, and this helper
        // lives as long as that application whenever it answers.
        application_answer(&mut connection, serial, &seeddesk_wait::Forever)?;
    }
    hold_dbus_application_name(&mut connection, service)
}

fn observe_application_handoff(
    endpoint: &Path,
    image: &activation_recipient::ProcessImage,
    process: seeddesk_core::process_facts::ProcessReference,
    outcome: application_handoff::Outcome,
) -> Result<bool> {
    // Independent image evidence is still required when reporting a result;
    // an exit/exec after delivery leaves policy with an unconfirmed operation.
    image.ensure_consistent()?;
    let body = application_handoff::encode(outcome)?;
    let reply = seeddesk_core::desktop_service::call_as_process(
        endpoint,
        &body,
        None,
        Some(seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: process.pid,
            start_ticks: process.start_ticks,
        }),
        Duration::from_secs(2),
    )?;
    application_handoff::decode_reply(&reply, false)
}

struct PayloadRecipient {
    owner: String,
    process: seeddesk_core::process_facts::ProcessReference,
    image: activation_recipient::ProcessImage,
}

fn activation_bus_call(
    connection: &mut Connection,
    member: &str,
    body: Vec<Value>,
) -> Result<Message> {
    let reply = bus_call(connection, member, body)?;
    ensure_activation_bus_answer(&reply)?;
    Ok(reply)
}

fn ensure_activation_bus_answer(reply: &Message) -> Result<()> {
    ensure!(
        reply.sender.as_deref() == Some(BUS_SERVICE) && reply.unix_fd_count() == 0,
        "unverified activation bus answer"
    );
    Ok(())
}

fn payload_name_owner(connection: &mut Connection, service: &str) -> Result<String> {
    let reply = activation_bus_call(
        connection,
        "GetNameOwner",
        vec![Value::Str(service.to_owned())],
    )?;
    match reply.body.as_slice() {
        [Value::Str(owner)] if owner.len() <= 255 && owner.starts_with(':') => Ok(owner.clone()),
        _ => bail!("the activation recipient has no exact bus owner"),
    }
}

fn payload_owner_pid(connection: &mut Connection, owner: &str) -> Result<u32> {
    let reply = activation_bus_call(
        connection,
        "GetConnectionUnixProcessID",
        vec![Value::Str(owner.to_owned())],
    )?;
    match reply.body.as_slice() {
        [Value::Uint32(pid)] if *pid != 0 => Ok(*pid),
        _ => bail!("the activation recipient has no exact process"),
    }
}

/// Starts `service` on this fresh bus. The bus answers once the application has
/// taken its name, however slowly it starts, and gives up on one that does not
/// by its own start limit.
fn start_payload_service(connection: &mut Connection, service: &str) -> Result<()> {
    let serial = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
            .with_body(vec![Value::Str(service.to_owned()), Value::Uint32(0)]),
    )?;
    let reply = connection.await_reply_however_long(serial)?;
    ensure_activation_bus_answer(&reply)?;
    ensure!(
        matches!(reply.body.as_slice(), [Value::Uint32(1 | 2)]),
        "the activation service did not start"
    );
    Ok(())
}

fn preflight_payload_recipient(
    connection: &mut Connection,
    service: &str,
    endpoint: &Path,
) -> Result<PayloadRecipient> {
    use seeddesk_core::{
        application_activation as wire, desktop_service, process_facts,
        service_principal::DelegatedProcessIdentity,
    };
    // No application method, target, action or platform data is sent by this
    // start-only operation. Tokens were consumed before reaching this point.
    start_payload_service(connection, service)?;
    // A bus in another PID namespace cannot authenticate local proc records.
    let own_name = connection.unique_name.clone();
    validate_bus_process_id(
        payload_owner_pid(connection, &own_name)?,
        std::process::id(),
    )?;
    let owner = payload_name_owner(connection, service)?;
    let pid = payload_owner_pid(connection, &owner)?;
    let proc_path = PathBuf::from(format!("/proc/{pid}"));
    let process =
        process_facts::reference(&proc_path, pid)?.context("activation recipient disappeared")?;
    let image = activation_recipient::ProcessImage::pin(process)?;
    let delegated = DelegatedProcessIdentity {
        pid,
        start_ticks: process.start_ticks,
    };
    delegated.validate()?;
    let recipient = PayloadRecipient {
        owner,
        process,
        image,
    };
    revalidate_payload_recipient(connection, service, &recipient)?;
    ensure!(
        desktop_service::register_principal_relay(endpoint, Duration::from_secs(2))?,
        "activation relay was not authenticated"
    );
    let reply = desktop_service::call_as_process(
        endpoint,
        wire::REQUEST,
        None,
        Some(delegated),
        Duration::from_secs(2),
    )?;
    ensure!(
        wire::decode_reply(&reply, false)?.allowed,
        "activation recipient was not admitted"
    );
    Ok(recipient)
}

fn revalidate_payload_recipient(
    connection: &mut Connection,
    service: &str,
    recipient: &PayloadRecipient,
) -> Result<()> {
    recipient.image.ensure_consistent()?;
    ensure!(
        payload_name_owner(connection, service)? == recipient.owner,
        "activation bus owner changed"
    );
    ensure!(
        payload_owner_pid(connection, &recipient.owner)? == recipient.process.pid,
        "activation process changed"
    );
    recipient.image.ensure_consistent()
}

/// The optional arguments after the service name of a D-Bus activation: at
/// most one desktop action and at most one `Open` URI, in either order.
fn dbus_activation_extras(rest: &[OsString]) -> Result<(Option<&str>, Option<&str>)> {
    let mut action = None;
    let mut open = None;
    for argument in rest {
        let argument = argument
            .to_str()
            .context("a D-Bus activation argument is not text")?;
        if let Some(uri) = argument.strip_prefix(DESKTOP_ENTRY_DBUS_OPEN_PREFIX) {
            if uri.is_empty()
                || uri.len() > MAX_OPEN_RESOURCE_BYTES
                || uri.chars().any(char::is_control)
                || open.replace(uri).is_some()
            {
                bail!("the D-Bus activation names an invalid or repeated resource");
            }
            continue;
        }
        if !valid_desktop_action_id(argument) || action.replace(argument).is_some() {
            bail!("the desktop action identity is invalid or repeated");
        }
    }
    Ok((action, open))
}

/// Resolves a file or URI: SeedDesk repo-app defaults launch via the active desktop (no CLI
/// exists), D-Bus entries receive the one-use token in Open platform data, and local files use
/// sandboxed MIME + GIO instead of xdg-open (links/folders only). Files whose type or handler
/// executes them (e.g. Windows apps, JAR, AppImage, Wine) are never auto-launched by default and go
/// to program_files.
fn open_resource(arguments: &[OsString]) -> Result<()> {
    let [resource] = arguments else {
        bail!("the open request must carry exactly one resource");
    };
    let bytes = resource.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_OPEN_RESOURCE_BYTES || bytes.contains(&0) {
        bail!("the open request is malformed");
    }
    let activation = take_launch_activation();
    let token = activation
        .token
        .as_deref()
        .and_then(OsStr::to_str)
        .filter(|token| valid_activation_token(token));
    let startup_id = activation
        .startup_id
        .as_deref()
        .and_then(OsStr::to_str)
        .filter(|value| valid_activation_token(value));

    let association = resource_association(resource)?;
    if association.runs_when_opened {
        if let Some(path) = association.local_path.as_deref() {
            return program_files::open(path, &association, token, startup_id);
        }
    }
    open_association(&association, resource, token, startup_id)
}

fn open_association(
    association: &ResourceAssociation,
    resource: &OsStr,
    token: Option<&str>,
    startup_id: Option<&str>,
) -> Result<()> {
    let chosen = Some(association.default_id.as_str()).filter(|identity| !identity.is_empty());
    let failed = |status: ExitStatus| {
        Err(anyhow::anyhow!(
            "{}",
            open_failure(status.code(), Some(&association.mime_type), chosen)
        ))
    };
    match opening(association, dbus_handler)? {
        Opening::SeedDeskApplication { application, path } => {
            open_with_seeddesk_application(application, path, &association.mime_type)
        }
        Opening::DBus { service, uri } => {
            let path = dbus_application_object_path(&service);
            deliver_dbus_application_call(
                &service,
                &path,
                "Open",
                open_application_body(uri, token, startup_id),
            )
        }
        Opening::Entry { desktop_id, path } => {
            let Some(entry) = find_desktop_entry(desktop_id) else {
                bail!(
                    "{}",
                    open_failure(Some(4), Some(&association.mime_type), chosen)
                );
            };
            let launched = launch_entry(&entry, path, token, startup_id)
                .context("start the program that opens this kind of file")?;
            if launched {
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "{}",
                    open_failure(Some(4), Some(&association.mime_type), chosen)
                ))
            }
        }
        Opening::SystemOpener => {
            let mut command = Command::new(XDG_OPEN_PATH);
            command.arg(resource);
            activation_environment(&mut command, token, startup_id);
            let status = command
                .status()
                .context("start the system resource opener")?;
            if status.success() {
                Ok(())
            } else {
                failed(status)
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Opening<'a> {
    SeedDeskApplication {
        application: &'a str,
        path: &'a Path,
    },
    DBus {
        service: String,
        uri: String,
    },
    Entry {
        desktop_id: &'a str,
        path: &'a Path,
    },
    /// The system `xdg-open`, for a link or a folder, which nothing reads to
    /// tell its type.
    SystemOpener,
}

/// The way `association` is opened. A file on this machine is never handed
/// to the system opener, which would read it again, outside any sandbox, to
/// tell its type: the program the sandboxed type names starts with it.
fn opening<'a>(
    association: &'a ResourceAssociation,
    dbus_handler: impl FnOnce(&ResourceAssociation) -> Result<Option<(String, String)>>,
) -> Result<Opening<'a>> {
    let file = association
        .local_path
        .as_deref()
        .filter(|_| association.mime_type != DIRECTORY_TYPE);
    match (
        seeddesk_application_for(&association.default_id),
        association.local_path.as_deref(),
    ) {
        (Some(application), Some(path)) => {
            return Ok(Opening::SeedDeskApplication { application, path });
        }
        // Fail explicitly rather than falling back to the system opener, which cannot resolve
        // SeedDesk's own app IDs.
        (Some(application), None) => bail!(
            "{application} is set to open {}, and SeedDesk's own apps open files rather than links. Choose another application for it in your mimeapps.list settings.",
            readable_kind(&association.mime_type)
        ),
        (None, _) => {}
    }
    if let Some((service, uri)) = dbus_handler(association)? {
        return Ok(Opening::DBus { service, uri });
    }
    let Some(path) = file else {
        return Ok(Opening::SystemOpener);
    };
    if association.default_id.is_empty() {
        bail!(
            "{}",
            open_failure(Some(3), Some(&association.mime_type), None)
        );
    }
    Ok(Opening::Entry {
        desktop_id: &association.default_id,
        path,
    })
}

/// Hands the launch's one-use activation proof to the program `command`
/// starts, in the environment every program on a Wayland session reads it
/// from, and nothing inherited in its place.
fn activation_environment(command: &mut Command, token: Option<&str>, startup_id: Option<&str>) {
    command
        .env_remove(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .env_remove(DESKTOP_STARTUP_ID_ENVIRONMENT);
    if let Some(token) = token {
        command.env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, token);
    }
    if let Some(startup_id) = startup_id {
        command.env(DESKTOP_STARTUP_ID_ENVIRONMENT, startup_id);
    }
}

/// Use filename-aware GIO so %k retains the original path (lost by keyfile-only loading / gio
/// launch).
fn launch_entry(
    entry: &Path,
    path: &Path,
    token: Option<&str>,
    startup_id: Option<&str>,
) -> io::Result<bool> {
    session_bus_gio::launch(entry, path, token, startup_id)
}

/// Reads and clears OPEN_REPORT_FD_ENVIRONMENT, accepting only a Unix SOCK_SEQPACKET descriptor
/// above stdio and setting close-on-exec immediately so handlers do not inherit it. Falls back to
/// stderr-only reporting if absent.
fn take_open_report() -> Option<OwnedFd> {
    let named = env::var_os(OPEN_REPORT_FD_ENVIRONMENT);
    env::remove_var(OPEN_REPORT_FD_ENVIRONMENT);
    open_report_socket(open_report_descriptor(named.as_deref())?)
}

fn open_report_descriptor(named: Option<&OsStr>) -> Option<libc::c_int> {
    let named = named?.to_str()?;
    if named.is_empty() || !named.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    named
        .parse::<libc::c_int>()
        .ok()
        .filter(|number| *number > 2)
}

fn open_report_socket(descriptor: libc::c_int) -> Option<OwnedFd> {
    let option = |name: libc::c_int| {
        let mut value: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: both pointers name locals of the sizes passed; an invalid
        // or non-socket descriptor only makes the call fail.
        let read = unsafe {
            libc::getsockopt(
                descriptor,
                libc::SOL_SOCKET,
                name,
                std::ptr::from_mut(&mut value).cast::<libc::c_void>(),
                &mut length,
            )
        };
        (read == 0 && length as usize == std::mem::size_of::<libc::c_int>()).then_some(value)
    };
    if option(libc::SO_DOMAIN) != Some(libc::AF_UNIX)
        || option(libc::SO_TYPE) != Some(libc::SOCK_SEQPACKET)
    {
        return None;
    }
    // SAFETY: F_SETFD changes only this descriptor's own flag.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return None;
    }
    // SAFETY: the opener handed this descriptor to this process alone, and
    // nothing else here names it.
    Some(unsafe { OwnedFd::from_raw_fd(descriptor) })
}

/// One report record: `failure` is why the open failed, as standard error
/// also says it, cut at a character boundary to fit the record.
fn open_report_record(failure: Option<&str>) -> Vec<u8> {
    let Some(failure) = failure else {
        return vec![OPEN_REPORT_VERSION, OPEN_REPORT_OPENED];
    };
    let mut end = failure.len().min(OPEN_REPORT_MAX_BYTES - 2);
    while !failure.is_char_boundary(end) {
        end -= 1;
    }
    let mut record = vec![OPEN_REPORT_VERSION, OPEN_REPORT_FAILED];
    record.extend_from_slice(&failure.as_bytes()[..end]);
    record
}

/// Sends the one report, once. An opener that has stopped listening is no
/// reason to fail or to wait: standard error and the exit status still say
/// how the open went.
fn send_open_report(report: &OwnedFd, failure: Option<&str>) {
    let record = open_report_record(failure);
    // SAFETY: the buffer is the record, of the length passed.
    let _ = unsafe {
        libc::send(
            report.as_raw_fd(),
            record.as_ptr().cast::<libc::c_void>(),
            record.len(),
            libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT,
        )
    };
}

fn readable_kind(mime_type: &str) -> String {
    match mime_type.strip_prefix(SCHEME_ASSOCIATION_PREFIX) {
        Some(scheme) => format!("{scheme}: links"),
        None => format!("{mime_type} files"),
    }
}

/// Maps xdg-open exit codes to actionable user causes (e.g., no registered handler vs. registered
/// program failed to start) instead of reporting a generic opener refusal.
fn open_failure(code: Option<i32>, mime_type: Option<&str>, chosen: Option<&str>) -> String {
    let kind = mime_type.map_or_else(|| "this".to_owned(), readable_kind);
    match code {
        Some(1) => "That address or file could not be understood. Check it, then try again.".to_owned(),
        Some(2) => "That file is no longer there.".to_owned(),
        Some(3) => format!(
            "Nothing on this machine is set to open {kind}. Choose an application for it in your mimeapps.list settings, then try again."
        ),
        Some(4) => match chosen {
            Some(chosen) => format!(
                "{chosen} is set to open {kind} and would not start. Repair that application or choose another one in your mimeapps.list settings, then try again."
            ),
            None => format!(
                "The program registered to open {kind} would not start. Choose another application for it in your mimeapps.list settings, then try again."
            ),
        },
        Some(other) => format!("The opening program gave up with code {other}."),
        None => "The opening program ended unexpectedly.".to_owned(),
    }
}

const SCHEME_ASSOCIATION_PREFIX: &str = "x-scheme-handler/";

/// How long a launch listens for the answer of an application that was already
/// running before it was called.
const APPLICATION_ANSWER: seeddesk_core::clock::Timer =
    seeddesk_core::clock::Timer::named("private_bus.application_answer");
const APPLICATION_ANSWER_WAIT: Duration = Duration::from_secs(5);

fn application_answer_bound() -> seeddesk_core::clock::Until {
    APPLICATION_ANSWER.until(seeddesk_core::clock::behaviour() + APPLICATION_ANSWER_WAIT)
}

/// Waits within bound for the reply to serial, returning None on timeout while keeping connection
/// usable so the caller can continue following the application; errors on refusal or bus/app
/// disconnect.
fn application_answer(
    connection: &mut Connection,
    serial: u32,
    bound: &impl seeddesk_wait::Bound,
) -> Result<Option<Message>> {
    use seeddesk_wait::Interest;
    loop {
        connection.flush()?;
        for message in connection.receive()? {
            if message.reply_serial != Some(serial) {
                continue;
            }
            if message.kind == dbus::MessageKind::Error {
                return Err(dbus::refusal_error(&message));
            }
            return Ok(Some(message));
        }
        if connection.is_closed() {
            bail!("the message bus closed the connection");
        }
        if connection.has_buffered_message() {
            continue;
        }
        #[cfg(test)]
        autostart_launch::component_tests::awaited_answer_checkpoint();
        let mut watched = vec![(connection.as_fd(), Interest::Readable)];
        if connection.wants_write() {
            watched.push((connection.as_fd(), Interest::Writable));
        }
        if seeddesk_wait::first_ready(&watched, bound)?.is_none() {
            return Ok(None);
        }
    }
}

/// Delivers a D-Bus application call, reusing an earlier private bus if present so auto-started
/// services stay on a fresh bus without leaking activation env to the daemon. Freshly started apps
/// are awaited indefinitely (tying helper/bus lifetime to name ownership), whereas already-running
/// apps get only a brief reply wait so silent instances do not accumulate idle helpers.
fn deliver_dbus_application_call(
    service: &str,
    path: &str,
    member: &str,
    body: Vec<Value>,
) -> Result<()> {
    deliver_dbus_application_call_on_bus(service, path, member, body, true, None)
}

fn deliver_dbus_application_call_on_bus(
    service: &str,
    path: &str,
    member: &str,
    body: Vec<Value>,
    reuse: bool,
    report: Option<&Path>,
) -> Result<()> {
    let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT)
        .context("the private session bus address is missing")?;
    let socket = unix_socket_from_bus_address(&address)?;
    // SAFETY: getuid always succeeds and reads no memory.
    let uid = unsafe { libc::getuid() };
    let existing = reuse
        .then(|| existing_dbus_application_bus(&socket, service, uid))
        .flatten();
    let reused_existing_bus = existing.is_some();
    let mut connection = match existing {
        Some(connection) => connection,
        None => Connection::open(&socket, uid)?,
    };
    // A file opened from a running program is delivered on that program's own
    // bus, where an earlier open may have started the application already.
    let already_running =
        reused_existing_bus || (reuse && dbus_name_has_owner(&mut connection, service)?);
    let serial = connection
        .send(Message::call(service, path, APPLICATION_INTERFACE, member).with_body(body))?;
    if already_running {
        let answer = application_answer(&mut connection, serial, &application_answer_bound())?;
        if answer.is_none() {
            // The bus handles one connection's messages in order, so this
            // answer says it has taken the call.
            dbus_name_has_owner(&mut connection, service)?;
            return Ok(());
        }
    } else {
        application_answer(&mut connection, serial, &seeddesk_wait::Forever)?;
    }
    if let Some(report) = report {
        // Losing a receipt must not retire the bus beneath a live application.
        if let Err(error) = autostart_launch::record(report, "running") {
            eprintln!("autostart_receipt_failed: {error}");
        }
    }

    // A previous launch's holder already owns the lifetime of that bus and
    // the application connected to it. This launch has delivered its request
    // and can retire its otherwise-unused private bus immediately.
    if reused_existing_bus {
        return Ok(());
    }

    hold_dbus_application_name(&mut connection, service)
}

fn hold_dbus_application_name(connection: &mut Connection, service: &str) -> Result<()> {
    // Subscribe to NameOwnerChanged before checking ownership so a release in between isn't missed.
    bus_call(
        connection,
        "AddMatch",
        vec![Value::Str(format!(
            "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{service}'"
        ))],
    )?;
    loop {
        connection.receive()?;
        if !dbus_name_has_owner(connection, service)? {
            break;
        }
        #[cfg(test)]
        autostart_launch::component_tests::held_name_checkpoint();
        connection.wait(None);
    }
    Ok(())
}

/// Association lookup result for a resource; default_id is empty when no handler is configured.
struct ResourceAssociation {
    mime_type: String,
    uri: String,
    local_path: Option<PathBuf>,
    default_id: String,
    /// A local file whose usual program runs it, by its type or by its
    /// program, which names no default.
    runs_when_opened: bool,
}

fn resource_association(resource: &OsStr) -> Result<ResourceAssociation> {
    let databases = file_type::Databases::of_this_process();
    // One patience for everything the association takes: the file's type,
    // then the machine's answer for it.
    let bound = FILE_TYPE.within(file_type::PATIENCE);
    let (mime_type, uri, local_path) = match resource_scheme(resource) {
        Some((scheme, uri)) if scheme.eq_ignore_ascii_case("file") => {
            // A file address with another machine's name, a query or a
            // fragment names no file here to open.
            let Some(path) = local_file_uri_path(uri) else {
                bail!("{}", open_failure(Some(1), None, None));
            };
            let mime_type = query_file_type_in(&path, &databases, &bound)?;
            (mime_type, uri.to_owned(), Some(path))
        }
        Some((scheme, uri)) => (
            format!("{SCHEME_ASSOCIATION_PREFIX}{}", scheme.to_ascii_lowercase()),
            uri.to_owned(),
            None,
        ),
        None => {
            let path = PathBuf::from(resource);
            let path = if path.is_absolute() {
                path
            } else {
                env::current_dir()
                    .context("read the resource opener's working directory")?
                    .join(path)
            };
            let mime_type = query_file_type_in(&path, &databases, &bound)?;
            (mime_type, file_uri(&path), Some(path))
        }
    };
    let resolution = seeddesk_core::associations::Snapshot::current().resolve(&mime_type);
    let file = local_path.is_some() && mime_type != DIRECTORY_TYPE;
    // Such a file is asked about whatever default is set for its type, even
    // one the person set: an Always for the type would start every later
    // file of it without a question.
    let (runs_when_opened, default_id) = if file {
        let runs_by_type = file_type::runs_when_opened(&mime_type, &databases);
        let default_id = if runs_by_type {
            String::new()
        } else {
            file_default(&mime_type, &resolution, || {
                query_gio_default(Command::new(GIO_PATH), &mime_type, &bound)
            })?
        };
        runs_when_opened(runs_by_type, default_id, &databases)
    } else {
        let default_id = association_default(&mime_type, &resolution, || {
            query_xdg_mime_default(&mime_type, &bound)
        })?;
        (false, default_id)
    };
    Ok(ResourceAssociation {
        mime_type,
        uri,
        local_path,
        default_id,
        runs_when_opened,
    })
}

/// Whether opening a local file runs it, by its type or by `default_id`, the
/// program it would open with, and the default that is left: none when it
/// does, so the file is asked about. SeedDesk's own apps run no file.
fn runs_when_opened(
    runs_by_type: bool,
    default_id: String,
    databases: &file_type::Databases,
) -> (bool, String) {
    let runs = runs_by_type
        || !default_id.is_empty()
            && seeddesk_application_for(&default_id).is_none()
            && file_type::program_runs_its_file(&default_id, databases);
    (runs, if runs { String::new() } else { default_id })
}

/// Resolves a local file's default handler via GIO (honoring GLib's mimeapps precedence, installed
/// check, and MIME refinement fallback), overridden first by the user's explicit "nothing" refusal
/// or SeedDesk repository-app choices (which lack .desktop entries).
fn file_default(
    mime_type: &str,
    resolution: &seeddesk_core::associations::Resolution,
    gio_default: impl FnOnce() -> Result<Option<String>>,
) -> Result<String> {
    match resolution.user_choice.as_deref() {
        Some("") => bail!("{}", open_failure(Some(3), Some(mime_type), None)),
        Some(identity) if seeddesk_application_for(identity).is_some() => Ok(identity.to_owned()),
        _ => Ok(gio_default()?.unwrap_or_default()),
    }
}

fn association_default(
    mime_type: &str,
    resolution: &seeddesk_core::associations::Resolution,
    system_default: impl FnOnce() -> Result<String>,
) -> Result<String> {
    // xdg-utils validates a default by its Exec command, so a valid
    // DBusActivatable-only entry can disappear from its answer. Preserve
    // the person's exact choice before using that machine-level fallback.
    match resolution.user_choice.as_deref() {
        Some("") => bail!("{}", open_failure(Some(3), Some(mime_type), None)),
        Some(identity) => Ok(identity.to_owned()),
        None => system_default(),
    }
}

fn dbus_handler(association: &ResourceAssociation) -> Result<Option<(String, String)>> {
    let desktop_id = &association.default_id;
    if !valid_desktop_file_id(desktop_id) {
        return Ok(None);
    }
    let Some(entry) = find_desktop_entry(desktop_id) else {
        return Ok(None);
    };
    dbus_handler_entry(association, &entry)
}

fn dbus_handler_entry(
    association: &ResourceAssociation,
    entry: &Path,
) -> Result<Option<(String, String)>> {
    let desktop_id = &association.default_id;
    if !valid_desktop_file_id(desktop_id) || !desktop_entry_is_dbus_activatable(entry)? {
        return Ok(None);
    }
    let service = desktop_id
        .strip_suffix(".desktop")
        .expect("a validated desktop file ID has its required suffix")
        .to_owned();
    if !valid_dbus_application_name(&service) {
        return Ok(None);
    }
    Ok(Some((service, association.uri.clone())))
}

fn seeddesk_application_for(desktop_id: &str) -> Option<&str> {
    let application = desktop_id
        .strip_prefix(SEEDDESK_ASSOCIATION_PREFIX)?
        .strip_suffix(SEEDDESK_ASSOCIATION_SUFFIX)?;
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= MAX_APPLICATION_ID_BYTES
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    let valid_repository = |repository: &str| {
        !repository.is_empty()
            && repository.len() <= MAX_REPOSITORY_NAME_BYTES
            && repository.as_bytes()[0].is_ascii_alphanumeric()
            && repository.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
    };
    let valid = match application.split_once('.') {
        None => valid_id(application),
        Some((id, repository)) => valid_id(id) && valid_repository(repository),
    };
    valid.then_some(application)
}

#[derive(Debug, PartialEq, Eq)]
enum SeedDeskOpenOutcome {
    Opened,
    Unavailable(String),
}

fn parse_seeddesk_open_reply(answer: &[u8]) -> Result<SeedDeskOpenOutcome> {
    let reply: serde_json::Value =
        serde_json::from_slice(answer).context("read the desktop's answer")?;
    match reply.get("result").and_then(serde_json::Value::as_str) {
        Some("opened") => Ok(SeedDeskOpenOutcome::Opened),
        Some("unavailable") => Ok(SeedDeskOpenOutcome::Unavailable(
            reply
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("the desktop could not open the file with that SeedDesk app")
                .to_owned(),
        )),
        _ => bail!("the desktop gave an answer this opener does not understand"),
    }
}

/// Asks the active desktop to open one local file with one of SeedDesk's own
/// apps, telling a desktop refusal apart from a failed call.
fn open_with_seeddesk_application_checked(
    application: &str,
    path: &Path,
    mime_type: &str,
) -> Result<SeedDeskOpenOutcome> {
    let request = serde_json::json!({
        "service": OPEN_WITH_SERVICE,
        "version": OPEN_WITH_SERVICE_VERSION,
        "operation": "open",
        "path": path.as_os_str().as_bytes(),
        "mime_type": mime_type,
        "kind": "app",
        "program": application,
    });
    let body = serde_json::to_vec(&request).context("encode the open request")?;
    let answer = desktop_service_call(&body)?;
    parse_seeddesk_open_reply(&answer)
}

/// Asks the active desktop to open one local file with one of SeedDesk's own
/// apps, through the same authenticated request File Explorer's **Open
/// with...** makes. The broker names this process's launch as the caller, so
/// the desktop treats it exactly as it treats File Explorer or the desktop's
/// own file opener.
fn open_with_seeddesk_application(application: &str, path: &Path, mime_type: &str) -> Result<()> {
    match open_with_seeddesk_application_checked(application, path, mime_type)? {
        SeedDeskOpenOutcome::Opened => Ok(()),
        SeedDeskOpenOutcome::Unavailable(reason) => bail!("{reason}"),
    }
}

const OPEN_WITH_SERVICE: &str = "open_with";
const OPEN_WITH_SERVICE_VERSION: u32 = 1;
const MAX_APPLICATION_ID_BYTES: usize = 48;
const MAX_REPOSITORY_NAME_BYTES: usize = 64;
const MAX_DESKTOP_SERVICE_BODY_BYTES: usize = 64 * 1024;
const DESKTOP_SERVICE_TIMEOUT: Duration = Duration::from_secs(4);

/// Sends a bounded request over the broker's application-service socket (the same packet boundary
/// repository apps use); the broker authenticates this process via launch ancestry before
/// forwarding to generation policy.
fn desktop_service_call(body: &[u8]) -> Result<Vec<u8>> {
    if body.len() > MAX_DESKTOP_SERVICE_BODY_BYTES {
        bail!("the desktop request is too large");
    }
    // SAFETY: getuid always succeeds and reads no memory.
    let uid = unsafe { libc::getuid() };
    seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        body,
        None,
        None,
        DESKTOP_SERVICE_TIMEOUT,
    )
    .context("ask the desktop")
}

/// The desktop-file identity the machine's own association lookup names for
/// `mime_type`, or empty when it names none or does not answer by the time
/// `bound` passes.
fn query_xdg_mime_default(mime_type: &str, bound: &impl seeddesk_wait::Bound) -> Result<String> {
    use seeddesk_wait::{bounded_output, Bounded, Output};
    let mut command = Command::new(XDG_MIME_PATH);
    command
        .args(["query", "default", mime_type])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let Bounded::Finished { status, output } =
        bounded_output(&mut command, Output::Stdout, 1024, bound)
            .context("start the system association resolver")?
    else {
        return Ok(String::new());
    };
    if !status.success() {
        return Ok(String::new());
    }
    let value = std::str::from_utf8(&output)
        .ok()
        .map(str::trim)
        .unwrap_or_default();
    Ok(value.to_owned())
}

const GIO_PATH: &str = "/usr/bin/gio";
/// The most of `gio mime`'s answer read: the default and every program
/// registered for the type, one desktop-file identity a line.
const MAXIMUM_GIO_MIME_ANSWER: usize = 1024 * 1024;

/// Runs gio mime (backed by g_app_info_get_default_for_type) and returns the default desktop ID, or
/// an error explaining spawn failures, oversized output, or timeouts past bound.
fn query_gio_default(
    mut command: Command,
    mime_type: &str,
    bound: &impl seeddesk_wait::Bound,
) -> Result<Option<String>> {
    use seeddesk_wait::{bounded_output, Bounded, Output};
    command
        .args(["mime", mime_type])
        // Untranslated, so the one line read is the one looked for.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let kind = readable_kind(mime_type);
    let output = match bounded_output(&mut command, Output::Stdout, MAXIMUM_GIO_MIME_ANSWER, bound)
        .context("start GIO's association lookup")?
    {
        Bounded::Finished { status, output } if status.success() => output,
        Bounded::Finished { .. } | Bounded::TooLong => {
            bail!("SeedDesk could not find out which program opens {kind}. Try again, or open the file from an application that supports it.")
        }
        Bounded::TimedOut => bail!(
            "Finding the program that opens {kind} took too long, so SeedDesk stopped. Try again, or open the file from an application that supports it."
        ),
    };
    Ok(gio_default_from(&String::from_utf8_lossy(&output)))
}

fn gio_default_from(answer: &str) -> Option<String> {
    let line = answer
        .lines()
        .find(|line| line.starts_with("Default application for "))?;
    let (_, identity) = line.rsplit_once(": ")?;
    let identity = identity.trim();
    valid_desktop_file_id(identity).then(|| identity.to_owned())
}

const FILE_TYPE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.open_file_type");

const UNKNOWN_FILE_TYPE: &str = "application/octet-stream";
const DIRECTORY_TYPE: &str = "inode/directory";

/// Identifies path via the desktop's sandboxed file-type check, mapping untyped files to
/// application/octet-stream; open/check failures return an error instead of falling back to
/// unsandboxed sniffing.
fn query_file_type_in(
    path: &Path,
    databases: &file_type::Databases,
    bound: &impl seeddesk_wait::Bound,
) -> Result<String> {
    use file_type::{identify, Failure};
    use std::os::unix::fs::OpenOptionsExt;
    // Wherever a link leads, as the lookup always followed it. Only the
    // sandboxed check reads the file, through this descriptor.
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("{}", open_failure(Some(2), None, None))
        }
        Err(error) => bail!("SeedDesk could not open that file: {error}."),
    };
    match identify(&file, path.file_name().unwrap_or_default(), databases, bound) {
        Ok(mime_type) => Ok(mime_type),
        Err(Failure::Unidentified) => Ok(UNKNOWN_FILE_TYPE.to_owned()),
        Err(failure) => bail!(
            "The file type could not be determined ({failure}). Try again, or open the file from an application that supports it."
        ),
    }
}

fn resource_scheme(resource: &OsStr) -> Option<(&str, &str)> {
    let resource = resource.to_str()?;
    if resource.chars().any(char::is_control) {
        return None;
    }
    let (scheme, _) = resource.split_once(':')?;
    let mut bytes = scheme.bytes();
    if !bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return None;
    }
    Some((scheme, resource))
}

/// Decode only a local `file:` URI. Remote authorities and ambiguous query or
/// fragment spellings stay with the system opener rather than being mistaken
/// for a local path during MIME lookup.
fn local_file_uri_path(uri: &str) -> Option<PathBuf> {
    let (_, mut encoded) = uri.split_once(':')?;
    if encoded.contains(['?', '#']) {
        return None;
    }
    if let Some(authority_and_path) = encoded.strip_prefix("//") {
        let slash = authority_and_path.find('/')?;
        let authority = &authority_and_path[..slash];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return None;
        }
        encoded = &authority_and_path[slash..];
    }
    if !encoded.starts_with('/') {
        return None;
    }
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = bytes.next().and_then(hex_digit)?;
        let low = bytes.next().and_then(hex_digit)?;
        decoded.push((high << 4) | low);
    }
    (!decoded.contains(&0)).then(|| PathBuf::from(OsString::from_vec(decoded)))
}

fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(*byte));
        } else {
            use std::fmt::Write as _;
            write!(&mut uri, "%{byte:02X}").expect("writing into a String cannot fail");
        }
    }
    uri
}

fn valid_desktop_file_id(value: &str) -> bool {
    value.ends_with(".desktop")
        && value.len() <= 255
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn find_desktop_entry(desktop_id: &str) -> Option<PathBuf> {
    file_type::find_desktop_entry(desktop_id, &file_type::Databases::of_this_process())
}

fn open_application_body(uri: String, token: Option<&str>, startup_id: Option<&str>) -> Vec<Value> {
    vec![
        Value::Array {
            element: "s".to_owned(),
            items: vec![Value::Str(uri)],
        },
        activation_platform_data(token, startup_id),
    ]
}

fn desktop_entry_is_dbus_activatable(path: &Path) -> Result<bool> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .context("open the associated desktop entry")?
        .take(MAX_DESKTOP_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read the associated desktop entry")?;
    if bytes.len() as u64 > MAX_DESKTOP_ENTRY_BYTES {
        return Ok(false);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(false);
    };
    let mut in_entry = false;
    let mut entry_seen = false;
    let mut kind = None;
    let mut activatable = None;
    let mut hidden = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            entry_seen |= in_entry;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let slot = match key.trim() {
            "Type" => &mut kind,
            "DBusActivatable" => &mut activatable,
            "Hidden" => &mut hidden,
            _ => continue,
        };
        if slot.replace(value.trim()).is_some() {
            return Ok(false);
        }
    }
    Ok(entry_seen
        && kind == Some("Application")
        && activatable == Some("true")
        && hidden != Some("true"))
}

/// Searches the session-private bus directory for an earlier bus owning service, preserving
/// per-launch isolation while giving single-instance D-Bus apps standard activation semantics.
/// Skips unreachable/stale sockets and falls back to a fresh bus.
fn existing_dbus_application_bus(
    current_socket: &Path,
    service: &str,
    uid: u32,
) -> Option<Connection> {
    if cooperation_disabled() {
        return None;
    }
    let directory = current_socket.parent()?;
    let mut sockets = fs::read_dir(directory)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path == current_socket
                || !entry.file_type().ok().is_some_and(|kind| kind.is_socket())
            {
                return None;
            }
            Some(path)
        })
        .collect::<Vec<_>>();
    sockets.sort_unstable();
    sockets
        .into_iter()
        .take(MAX_EXISTING_APPLICATION_BUSES)
        .find_map(|socket| {
            let mut connection = Connection::open(&socket, uid).ok()?;
            dbus_name_has_owner(&mut connection, service)
                .ok()
                .filter(|owned| *owned)
                .map(|_| connection)
        })
}

fn cooperation_disabled() -> bool {
    env::var_os(seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT).as_deref()
        == Some(OsStr::new("1"))
}

fn dbus_name_has_owner(connection: &mut Connection, service: &str) -> Result<bool> {
    let reply = bus_call(
        connection,
        "NameHasOwner",
        vec![Value::Str(service.to_owned())],
    )?;
    match reply.body.as_slice() {
        [Value::Bool(has_owner)] => Ok(*has_owner),
        _ => bail!("the private session bus returned an invalid name-owner answer"),
    }
}

fn activation_platform_data(token: Option<&str>, startup_id: Option<&str>) -> Value {
    let mut items = Vec::new();
    if let Some(token) = token {
        items.push(Value::DictEntry(
            Box::new(Value::Str("activation-token".to_owned())),
            Box::new(Value::Variant(Box::new(Value::Str(token.to_owned())))),
        ));
    }
    if let Some(startup_id) = startup_id {
        items.push(Value::DictEntry(
            Box::new(Value::Str("desktop-startup-id".to_owned())),
            Box::new(Value::Variant(Box::new(Value::Str(startup_id.to_owned())))),
        ));
    }
    Value::Array {
        element: "{sv}".to_owned(),
        items,
    }
}

fn valid_activation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ACTIVATION_TOKEN_BYTES
        && !token.chars().any(char::is_control)
}

fn valid_dbus_application_name(name: &str) -> bool {
    dbus_activation_payload::valid_service_name(name)
}

fn valid_desktop_action_id(action: &str) -> bool {
    !action.is_empty()
        && action.len() <= 255
        && action
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn dbus_application_object_path(service: &str) -> String {
    let mut path = String::with_capacity(service.len() + 1);
    path.push('/');
    for byte in service.bytes() {
        path.push(match byte {
            b'.' => '/',
            b'-' => '_',
            other => char::from(other),
        });
    }
    path
}

/// A no-fork bus daemon kept in the launch's namespace so activated services inherit the same
/// runtime, display sockets, and broker-authenticated identity, while its separate process group
/// distinguishes those services from launched programs.
pub struct SessionBus {
    child: Child,
    end: seeddesk_wait::Process,
    stopped: bool,
    address: OsString,
    socket: PathBuf,
    /// The group inherited by services this daemon activates. Those services
    /// are part of the bus itself, so they cannot be allowed to keep their own
    /// bus alive forever after the launched application has gone.
    process_group: i32,
    socket_cleanup: Option<PrivateBusSocket>,
    _temporary_directory: Option<tempfile::TempDir>,
    _configuration: service_relay_launcher::ProtectedBusConfiguration,
    non_owning_observers: Vec<AuthenticatedObserver>,
}

/// The broker identifies its retained helper in an authenticated lease reply.
/// A live pidfd and matching birth keep that identity distinct from a numeric
/// PID reused after the helper exits. Only the holder's lease owner adds one.
type CooperationLease = seeddesk_core::socket_end::EndOnDrop<std::os::unix::net::UnixStream>;

struct AuthenticatedObserver {
    identity: seeddesk_core::process_facts::ProcessReference,
    process: seeddesk_wait::Process,
    lease: std::sync::Weak<CooperationLease>,
}

impl AuthenticatedObserver {
    fn pin(
        identity: seeddesk_core::process_facts::ProcessReference,
        lease: std::sync::Weak<CooperationLease>,
    ) -> Result<Self> {
        let process = seeddesk_wait::Process::pin(identity.pid)?
            .context("the cooperation observer ended before its lease was ready")?;
        let observer = Self {
            identity,
            process,
            lease,
        };
        anyhow::ensure!(
            observer.current(),
            "the cooperation observer incarnation changed"
        );
        Ok(observer)
    }

    fn current(&self) -> bool {
        self.lease.upgrade().is_some_and(|lease| {
            let mut byte = 0_u8;
            // An observer exclusion stands only while this exact returned
            // lease is live. Do not retain another FD or a strong lease copy.
            let received = unsafe {
                libc::recv(
                    lease.as_raw_fd(),
                    (&raw mut byte).cast(),
                    1,
                    libc::MSG_DONTWAIT | libc::MSG_PEEK,
                )
            };
            received < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
        }) && self.process.ended().is_ok_and(|ended| !ended)
            && process_identity(self.identity.pid)
                .is_some_and(|current| current.start_ticks == self.identity.start_ticks)
    }
}

/// Retire only the socket this daemon actually created, including after a kill.
struct PrivateBusSocket {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl PrivateBusSocket {
    fn pin(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path).context("inspect the private bus socket")?;
        if !metadata.file_type().is_socket() {
            bail!("the private bus address does not name a socket");
        }
        Ok(Self {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn remove(&self) {
        if let Ok(metadata) = fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

fn daemon_arguments(configuration: Option<&Path>, address: &str) -> Vec<OsString> {
    let mut arguments = ["--nofork", "--nopidfile", "--print-address=1"]
        .map(OsString::from)
        .to_vec();
    if let Some(configuration) = configuration {
        let mut option = OsString::from("--config-file=");
        option.push(configuration);
        arguments.push(option);
    } else {
        arguments.push(OsString::from("--session"));
    }
    // --address replaces every configured <listen>, retaining included auth,
    // activation and service policy without inheriting /tmp or abstract sockets.
    arguments.push(OsString::from(format!("--address={address}")));
    arguments
}

fn filesystem_listen_address(kind: &str, path: &Path) -> String {
    let mut address = format!("unix:{kind}=");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/_-.\\*".contains(byte) {
            address.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            write!(address, "%{byte:02x}").expect("write a filesystem address into a string");
        }
    }
    address
}

impl SessionBus {
    pub fn socket(&self) -> &Path {
        &self.socket
    }
    pub fn address(&self) -> &OsStr {
        &self.address
    }
    pub fn process_id(&self) -> u32 {
        self.child.id()
    }

    pub fn start(configuration: Option<&Path>, socket_directory: Option<&Path>) -> Result<Self> {
        Self::start_with_policy(
            configuration,
            socket_directory,
            service_relay_launcher::BusPolicyOptions::default(),
        )
    }

    pub fn start_with_policy(
        configuration: Option<&Path>,
        socket_directory: Option<&Path>,
        policy: service_relay_launcher::BusPolicyOptions,
    ) -> Result<Self> {
        Self::start_with_environment(configuration, socket_directory, policy, &[])
    }

    /// [`Self::start_with_policy`], with `environment` given to the daemon,
    /// and so to every service it starts, in place of this process's values.
    pub fn start_with_environment(
        configuration: Option<&Path>,
        socket_directory: Option<&Path>,
        policy: service_relay_launcher::BusPolicyOptions,
        environment: &[(OsString, OsString)],
    ) -> Result<Self> {
        // Legacy re-entry commands pass only config; check sibling bus/ dir to preserve tray
        // rendezvous.
        let legacy_directory = configuration
            .and_then(Path::parent)
            .map(|parent| parent.join("bus"))
            .filter(|directory| directory.is_dir());
        let socket_directory = socket_directory.or(legacy_directory.as_deref());
        let temporary_directory = if socket_directory.is_none() {
            Some(
                tempfile::Builder::new()
                    .prefix("seeddesk-private-bus-")
                    .tempdir()
                    .context("prepare a private fallback bus directory")?,
            )
        } else {
            None
        };
        let directory =
            socket_directory.unwrap_or_else(|| temporary_directory.as_ref().unwrap().path());
        let address = filesystem_listen_address("dir", directory);
        #[cfg(test)]
        let address = env::var_os(TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT)
            .map(|socket| filesystem_listen_address("path", Path::new(&socket)))
            .unwrap_or(address);
        let protected_configuration =
            service_relay_launcher::ProtectedBusConfiguration::new_with_policy(
                configuration,
                policy,
            )?;
        let mut command = Command::new(DBUS_DAEMON_PATH);
        service_relay_launcher::clear_daemon_environment(&mut command);
        command.envs(environment.iter().map(|(name, value)| (name, value)));
        // Isolate daemon in a new session so apps cannot join its process group or impersonate
        // helpers.
        command.args(daemon_arguments(
            Some(&protected_configuration.path()),
            &address,
        ));
        // If the broker has to kill this holder, the daemon has to release the
        // launch's mount namespace without relying on user-space cleanup that
        // can no longer run. Arm that relationship in the child itself and
        // close the fork-to-prctl race by verifying the parent afterwards.
        //
        // SAFETY: pre_exec is called after fork and before exec. getpid,
        // getppid, prctl and constructing last_os_error use no shared process
        // state that can deadlock in this child.
        let holder_pid = unsafe { libc::getpid() };
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != holder_pid {
                    return Err(io::Error::from_raw_os_error(libc::ECHILD));
                }
                Ok(())
            });
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start the private session bus")?;
        let process_group = match i32::try_from(child.id()) {
            Ok(process_group) => process_group,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("the private session bus has an invalid process identifier");
            }
        };
        let end = match seeddesk_wait::Process::of_child(&child) {
            Ok(end) => end,
            Err(error) => {
                signal_process_group(process_group, libc::SIGKILL);
                let _ = child.wait();
                return Err(error).context("pin the private session bus process");
            }
        };
        let stdout = child
            .stdout
            .take()
            .context("the private session bus returned no address stream")?;
        let (address_sender, address_receiver) = mpsc::sync_channel(1);
        // Deliberately detached: activated services may inherit stdout and otherwise freeze launch
        // cleanup on join.
        let _ = thread::spawn(move || {
            let mut output = BufReader::new(stdout);
            let mut first_line = String::new();
            let answer = output.read_line(&mut first_line).map(|_| first_line);
            let _ = address_sender.send(answer);
            // Drain remaining stdout to /dev/null so the daemon never hits SIGPIPE.
            let _ = io::copy(&mut output, &mut io::sink());
        });
        let mut bus = Self {
            child,
            end,
            stopped: false,
            address: OsString::new(),
            socket: PathBuf::new(),
            process_group,
            socket_cleanup: None,
            _temporary_directory: temporary_directory,
            _configuration: protected_configuration,
            non_owning_observers: Vec::new(),
        };
        // The daemon's answer is waited for on its watchdog; the channel's own
        // timeout only ends one wait early.
        let deadline = BUS_START.deadline(BUS_START_TIMEOUT);
        let received = loop {
            match address_receiver.recv_timeout(BUS_START.remaining(deadline)) {
                Err(mpsc::RecvTimeoutError::Timeout) if !BUS_START.expired(deadline) => {}
                received => break received,
            }
        };
        let printed = match received {
            Ok(Ok(printed)) => printed,
            Ok(Err(error)) => {
                bus.stop();
                return Err(error).context("read the private session bus address");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                bus.stop();
                bail!(
                    "the private session bus did not start within {} seconds",
                    BUS_START_TIMEOUT.as_secs()
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                bus.stop();
                bail!("the private session bus ended before reporting its address");
            }
        };
        let address = printed.trim_end_matches(['\r', '\n']);
        if !address.starts_with("unix:")
            || address.contains(';')
            || address.len() > MAX_BUS_ADDRESS_BYTES
            || address.chars().any(char::is_control)
        {
            bus.stop();
            bail!("the private session bus reported an invalid address");
        }
        bus.socket = unix_socket_from_bus_address(address)
            .context("read the private session bus socket from its address")?;
        bus.socket_cleanup = Some(PrivateBusSocket::pin(&bus.socket)?);
        bus.address = OsString::from(address);
        #[cfg(test)]
        session_bus_lifetime_tests::checkpoint("bus-started", Some(bus.child.id()));
        Ok(bus)
    }

    fn stop(&mut self) {
        if !stop_service_group(
            &mut self.stopped,
            |signal| signal_process_group(self.process_group, signal),
            || {
                (
                    self.end.ended().unwrap_or(false),
                    process_group_members(self.process_group).ok(),
                )
            },
            |deadline, members| {
                #[cfg(test)]
                session_bus_lifetime_tests::cleanup_checkpoint("group-stop-wait", None);
                let ends = members
                    .iter()
                    .filter_map(|pid| seeddesk_wait::Process::pin(*pid).ok().flatten())
                    .filter(|end| !end.ended().unwrap_or(false))
                    .collect::<Vec<_>>();
                let watched = ends
                    .iter()
                    .map(|end| {
                        (
                            std::os::fd::AsFd::as_fd(end),
                            seeddesk_wait::Interest::Readable,
                        )
                    })
                    .collect::<Vec<_>>();
                if watched.is_empty() {
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt procfs scan or pidfd failure offers no event; bounded reinspection
                    let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                        BUS_STOP.remaining(deadline).min(Duration::from_millis(10)),
                    ));
                } else {
                    let _ = seeddesk_wait::first_ready(&watched, &BUS_STOP.until(deadline));
                }
            },
        ) {
            return;
        }
        let _ = self.child.wait();
        if let Some(socket) = &self.socket_cleanup {
            socket.remove();
        }
    }
}

/// The daemon stays unreaped throughout this sequence, anchoring the group.
fn stop_service_group(
    stopped: &mut bool,
    mut signal: impl FnMut(i32),
    mut observe: impl FnMut() -> (bool, Option<Vec<u32>>),
    mut wait: impl FnMut(Instant, &[u32]),
) -> bool {
    if *stopped {
        return false;
    }
    *stopped = true;
    signal(libc::SIGTERM);
    let deadline = BUS_STOP.deadline(BUS_STOP_TIMEOUT);
    loop {
        let (ended, members) = observe();
        if ended && members.as_ref().is_some_and(Vec::is_empty) {
            break;
        }
        if BUS_STOP.expired(deadline) {
            break;
        }
        wait(deadline, members.as_deref().unwrap_or_default());
    }
    signal(libc::SIGKILL);
    true
}

fn signal_process_group(process_group: i32, signal: i32) {
    // SAFETY: a negative PID asks the kernel to signal exactly this process
    // group. The live, unreaped bus child anchors the number whenever this is
    // called from the normal stop path; a group already gone is harmless.
    unsafe {
        libc::kill(-process_group, signal);
    }
}

/// The processes of `process_group` this process can see, the reaped ones
/// excepted.
fn process_group_members(process_group: i32) -> io::Result<Vec<u32>> {
    let mut members = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let (_, after) = stat
            .rsplit_once(')')
            .ok_or_else(|| io::Error::other("invalid process status"))?;
        let mut fields = after.split_whitespace();
        let state = fields.next();
        let group = fields.nth(1).and_then(|group| group.parse::<i32>().ok());
        if group == Some(process_group) && !matches!(state, Some("Z" | "X")) {
            members.push(pid);
        }
    }
    Ok(members)
}

impl Drop for SessionBus {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_until_address_is_unheld(bus: &mut SessionBus) -> Result<()> {
    let assignment = bus_address_assignment(&bus.address);
    let socket = bus.socket.clone();
    let bus_process_group = bus.process_group;
    wait_until_address_is_unheld_with(
        &assignment,
        bus_process_group,
        ADDRESS_WAIT_POLICY,
        || {
            bus.end
                .ended()
                .context("inspect the private session bus process")
        },
        || {
            let observers = bus
                .non_owning_observers
                .iter()
                .filter(|observer| observer.current())
                .map(|observer| observer.identity)
                .collect::<Vec<_>>();
            inherited_bus_holder_observed(&socket, &assignment, bus_process_group, &observers)
        },
    )
}

fn wait_until_address_is_unheld_with(
    assignment: &[u8],
    bus_process_group: i32,
    policy: AddressWaitPolicy,
    mut bus_status: impl FnMut() -> Result<bool>,
    mut observe_holder: impl FnMut() -> Result<Option<KnownHolder>>,
) -> Result<()> {
    let mut known_holder: Option<KnownHolder> = None;
    let mut absent_since = None;
    let mut observation_failure: Option<(Instant, anyhow::Error)> = None;
    loop {
        if bus_status()? {
            bail!(
                "the private session bus exited while SeedDesk was checking for applications that still use it"
            );
        }
        // Track only known_holder until it disappears before rescanning for descendants, avoiding
        // continuous /proc and connection polling when long-lived apps like browsers retain a bus
        // for hours.
        if known_holder
            .as_ref()
            .is_some_and(|holder| holder.still_holds(assignment, bus_process_group))
        {
            absent_since = None;
            observation_failure = None;
        } else {
            known_holder = None;
            match observe_holder() {
                Ok(Some(found)) => {
                    known_holder = Some(found);
                    absent_since = None;
                    observation_failure = None;
                }
                Ok(None) => {
                    observation_failure = None;
                    let now = seeddesk_core::clock::behaviour();
                    let since = absent_since.get_or_insert(now);
                    if now.duration_since(*since) >= policy.absence_grace {
                        return Ok(());
                    }
                }
                Err(error) => {
                    absent_since = None;
                    let now = seeddesk_core::clock::behaviour();
                    if observation_failure.is_none() {
                        observation_failure = Some((now, error));
                    }
                    if observation_failure.as_ref().is_some_and(|(since, _)| {
                        now.duration_since(*since) >= policy.observation_failure_grace
                    }) {
                        let (_, first_error) = observation_failure
                            .take()
                            .expect("the elapsed failure came from this record");
                        return Err(first_error).context(
                            "repeatedly could not determine whether an application still used the private session bus",
                        );
                    }
                }
            }
        }
        #[cfg(test)]
        session_bus_lifetime_tests::checkpoint(
            if known_holder.is_some() {
                "address-held"
            } else if absent_since.is_some() {
                "address-absent"
            } else {
                "address-unavailable"
            },
            None,
        );
        // Use real time for scan_interval so tests advancing behaviour time don't stall scans.
        let next_scan = seeddesk_wait::Once::after(policy.scan_interval);
        match known_holder
            .as_ref()
            .and_then(KnownHolder::pid)
            .and_then(|pid| seeddesk_wait::Process::pin(pid).ok().flatten())
        {
            Some(holder) => {
                let _ = holder.wait(&next_scan);
            }
            None => {
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt an application that starts or stops using the private bus announces it
                // to no one; holders are looked for again on the scan cadence
                let _ = seeddesk_wait::pause(&next_scan);
            }
        }
    }
}

#[derive(Debug)]
enum KnownHolder {
    /// A readable environment proves that this process inherited the address.
    Environment(PathBuf),
    /// An authenticated connection proves that a process whose environment is
    /// protected is using the bus. Its start time prevents PID reuse from
    /// extending the lifetime after that process ends.
    Connection(ProcessIdentity),
}

impl KnownHolder {
    fn pid(&self) -> Option<u32> {
        match self {
            Self::Environment(environment) => {
                environment.parent()?.file_name()?.to_str()?.parse().ok()
            }
            Self::Connection(identity) => Some(identity.pid),
        }
    }

    fn still_holds(&self, assignment: &[u8], bus_process_group: i32) -> bool {
        match self {
            Self::Environment(environment) => {
                external_environment_holds(environment, assignment, bus_process_group)
            }
            Self::Connection(identity) => identity.still_exists(),
        }
    }
}

#[cfg(test)]
fn inherited_bus_holder(
    socket: &Path,
    assignment: &[u8],
    bus_process_group: i32,
) -> Result<Option<KnownHolder>> {
    inherited_bus_holder_observed(socket, assignment, bus_process_group, &[])
}

fn inherited_bus_holder_observed(
    socket: &Path,
    assignment: &[u8],
    bus_process_group: i32,
    observers: &[seeddesk_core::process_facts::ProcessReference],
) -> Result<Option<KnownHolder>> {
    local_process_identity()?;
    if let Some(environment) = address_holder(assignment, bus_process_group)
        .map_err(|()| anyhow::anyhow!("read the process table"))?
    {
        return Ok(Some(KnownHolder::Environment(environment)));
    }
    if let Some(identity) =
        connection_holder_observed(socket, assignment, bus_process_group, observers)?
    {
        return Ok(Some(KnownHolder::Connection(identity)));
    }
    Ok(activated_application_holder(socket, bus_process_group)?.map(KnownHolder::Connection))
}

/// Detects apps activated directly by a toolkit (which inherit the daemon's process group like
/// helpers) by matching installed DBusActivatable entries to live authenticated name owners;
/// queries only the daemon, never potentially unresponsive apps.
fn activated_application_holder(
    socket: &Path,
    bus_process_group: i32,
) -> Result<Option<ProcessIdentity>> {
    // SAFETY: getuid only reads this process's identity.
    let mut connection = Connection::open(socket, unsafe { libc::getuid() })?;
    let reply = bus_call(&mut connection, "ListNames", Vec::new())?;
    let names = reply
        .body
        .first()
        .and_then(Value::as_array)
        .context("the private session bus did not list its application names")?;
    for name in names.iter().filter_map(Value::as_str) {
        if name == BUS_SERVICE || !valid_dbus_application_name(name) {
            continue;
        }
        let Some(entry) = find_desktop_entry(&format!("{name}.desktop")) else {
            continue;
        };
        if !desktop_entry_is_dbus_activatable(&entry)? {
            continue;
        }
        // An owner can release its name during the snapshot. A missing owner
        // proves no retention; it is checked again after the absence grace.
        let Ok(pid) = bus_connection_process_id(&mut connection, name) else {
            continue;
        };
        if let Some(identity) =
            process_identity(pid).filter(|identity| identity.process_group == bus_process_group)
        {
            return Ok(Some(identity));
        }
    }
    Ok(None)
}

fn bus_address_assignment(address: &OsStr) -> Vec<u8> {
    let mut assignment = Vec::from(SESSION_BUS_ADDRESS_ENVIRONMENT.as_bytes());
    assignment.push(b'=');
    assignment.extend_from_slice(address.as_bytes());
    assignment
}

fn environment_holds(environment: &Path, assignment: &[u8]) -> bool {
    fs::read(environment).is_ok_and(|environment| environment_contains(&environment, assignment))
}

fn environment_contains(environment: &[u8], assignment: &[u8]) -> bool {
    environment
        .split(|byte| *byte == 0)
        .any(|value| value == assignment)
}

/// Checks if environment belongs to a process outside bus_process_group carrying assignment; if
/// reading /proc/<pid>/stat races with process exit, conservatively returns true for this pass.
fn external_environment_holds(
    environment: &Path,
    assignment: &[u8],
    bus_process_group: i32,
) -> bool {
    if !environment_holds(environment, assignment) {
        return false;
    }
    process_group_for_environment(environment).is_none_or(|group| group != bus_process_group)
}

/// The process-group field from the `/proc/<pid>/stat` beside `environment`.
/// The command name is parenthesized and may itself contain spaces or closing
/// parentheses, so fields are counted only after its final closing delimiter.
fn process_group_for_environment(environment: &Path) -> Option<i32> {
    let pid = environment.parent()?.file_name()?.to_str()?.parse().ok()?;
    process_identity(pid).map(|identity| identity.process_group)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    process_group: i32,
    start_ticks: u64,
}

impl ProcessIdentity {
    fn still_exists(self) -> bool {
        process_identity(self.pid).is_some_and(|current| current == self)
    }
}

fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    process_identity_from_stat(pid, &fs::read(format!("/proc/{pid}/stat")).ok()?)
}

fn process_id_from_stat(stat: &[u8]) -> Option<u32> {
    let end = stat.iter().position(|byte| byte.is_ascii_whitespace())?;
    std::str::from_utf8(stat.get(..end)?).ok()?.parse().ok()
}

/// Count fields after final ')' because comm in /proc/<pid>/stat may contain spaces or ')'.
fn process_identity_from_stat(pid: u32, stat: &[u8]) -> Option<ProcessIdentity> {
    if process_id_from_stat(stat)? != pid {
        return None;
    }
    let command_end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = stat
        .get(command_end + 1..)?
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty());
    let process_group = std::str::from_utf8(fields.nth(2)?).ok()?.parse().ok()?;
    // `nth(2)` consumed state, parent PID, and process group. Start time is
    // field 22, sixteen fields after process group (field 5).
    let start_ticks = std::str::from_utf8(fields.nth(16)?).ok()?.parse().ok()?;
    Some(ProcessIdentity {
        pid,
        process_group,
        start_ticks,
    })
}

fn local_process_identity() -> Result<ProcessIdentity> {
    let pid = std::process::id();
    // SAFETY: getpgrp always succeeds and reads no memory.
    let process_group = unsafe { libc::getpgrp() };
    let stat = fs::read("/proc/self/stat").context("read this process from /proc")?;
    local_process_identity_from_stat(pid, process_group, &stat)
}

fn local_process_identity_from_stat(
    pid: u32,
    process_group: i32,
    stat: &[u8],
) -> Result<ProcessIdentity> {
    let proc_pid = process_id_from_stat(stat).context("read the process identifier from /proc")?;
    if proc_pid != pid {
        bail!(
            "the running process and /proc use different PID namespaces (process PID {pid}, /proc PID {proc_pid})"
        );
    }
    let identity = process_identity_from_stat(pid, stat)
        .context("read the current process identity from /proc")?;
    if identity.process_group != process_group {
        bail!(
            "the running process and /proc disagree about its process group (process group {process_group}, /proc process group {})",
            identity.process_group
        );
    }
    Ok(identity)
}

/// One independently launched process with a readable environment carrying
/// this bus, or no such process. Protected environments are covered by the
/// authenticated-connection scan which follows this one.
fn address_holder(
    assignment: &[u8],
    bus_process_group: i32,
) -> Result<Option<std::path::PathBuf>, ()> {
    let processes = fs::read_dir("/proc").map_err(|_| ())?;
    Ok(processes
        .flatten()
        .filter(|entry| entry.file_name().as_bytes().iter().all(u8::is_ascii_digit))
        .map(|entry| entry.path().join("environ"))
        .find(|environment| external_environment_holds(environment, assignment, bus_process_group)))
}

/// Finds bus-connected holders whose /proc/<pid>/environ is unreadable (e.g. Chromium) via D-Bus
/// peer PID auth; processes with readable environments must still carry the inherited address to
/// exclude tray and portal hosts observing the socket.
fn connection_holder_observed(
    socket: &Path,
    assignment: &[u8],
    bus_process_group: i32,
    observers: &[seeddesk_core::process_facts::ProcessReference],
) -> Result<Option<ProcessIdentity>> {
    for pid in bus_connection_processes(socket)? {
        let Some(identity) = process_identity(pid) else {
            continue;
        };
        let environment = fs::read(format!("/proc/{pid}/environ"));
        if connection_evidence_holds_observed(
            identity,
            bus_process_group,
            environment.as_deref().map_err(io::Error::kind),
            assignment,
            observers,
        ) {
            return Ok(Some(identity));
        }
    }
    Ok(None)
}

#[cfg(test)]
fn connection_evidence_holds(
    identity: ProcessIdentity,
    bus_process_group: i32,
    environment: std::result::Result<&[u8], io::ErrorKind>,
    assignment: &[u8],
) -> bool {
    connection_evidence_holds_observed(identity, bus_process_group, environment, assignment, &[])
}

fn connection_evidence_holds_observed(
    identity: ProcessIdentity,
    bus_process_group: i32,
    environment: std::result::Result<&[u8], io::ErrorKind>,
    assignment: &[u8],
    observers: &[seeddesk_core::process_facts::ProcessReference],
) -> bool {
    // The connection used for this inspection and every service the daemon
    // activated are mechanics of the bus, not reasons for it to retain itself.
    if identity.pid == std::process::id() || identity.process_group == bus_process_group {
        return false;
    }
    if observers.iter().any(|observer| {
        observer.pid == identity.pid && observer.start_ticks == identity.start_ticks
    }) {
        return false;
    }
    match environment {
        Ok(environment) => environment_contains(environment, assignment),
        // Treat unreadable environ (e.g. Chromium PR_SET_DUMPABLE=0 PermissionDenied) as still
        // holding the authenticated connection.
        Err(io::ErrorKind::NotFound) => false,
        Err(_) => true,
    }
}

fn bus_connection_processes(socket: &Path) -> Result<Vec<u32>> {
    // SAFETY: getuid always succeeds and reads no memory.
    let uid = unsafe { libc::getuid() };
    let mut connection = Connection::open(socket, uid)?;
    let own_name = connection.unique_name.clone();
    let own_pid = bus_connection_process_id(&mut connection, &own_name)?;
    let local_pid = local_process_identity()?.pid;
    validate_bus_process_id(own_pid, local_pid)?;
    let names = bus_call(&mut connection, "ListNames", Vec::new())?;
    let names = names
        .body
        .first()
        .and_then(Value::as_array)
        .context("the private session bus did not list its connections")?;
    let mut processes = Vec::new();
    for name in names.iter().filter_map(Value::as_str) {
        if !name.starts_with(':') || name == own_name {
            continue;
        }
        let pid = bus_connection_process_id(&mut connection, name)?;
        if !processes.contains(&pid) {
            processes.push(pid);
        }
    }
    Ok(processes)
}

fn validate_bus_process_id(bus_pid: u32, local_pid: u32) -> Result<()> {
    if bus_pid != local_pid {
        bail!(
            "the private session bus and /proc use different PID namespaces (bus PID {bus_pid}, /proc PID {local_pid})"
        );
    }
    Ok(())
}

fn bus_connection_process_id(connection: &mut Connection, name: &str) -> Result<u32> {
    let reply = bus_call(
        connection,
        "GetConnectionUnixProcessID",
        vec![Value::Str(name.to_owned())],
    )?;
    reply
        .body
        .first()
        .and_then(Value::as_i64)
        .and_then(|pid| u32::try_from(pid).ok())
        .context("the private session bus did not identify one connection")
}

pub fn bus_call(connection: &mut Connection, member: &str, body: Vec<Value>) -> Result<Message> {
    let serial = connection
        .send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, member).with_body(body))?;
    connection.await_reply(serial)
}

/// The filesystem socket in the one Unix address printed by the private bus.
/// D-Bus percent-escapes bytes which are not safe in an address value.
fn unix_socket_from_bus_address(address: &str) -> Result<PathBuf> {
    let encoded = address
        .split(';')
        .find_map(|entry| {
            entry
                .strip_prefix("unix:")?
                .split(',')
                .find_map(|property| property.strip_prefix("path="))
        })
        .context("the private session bus address names no filesystem socket")?;
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.as_bytes().iter().copied();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = bytes.next().and_then(hex_digit);
        let low = bytes.next().and_then(hex_digit);
        let (Some(high), Some(low)) = (high, low) else {
            bail!("the private session bus address has an invalid escape");
        };
        decoded.push((high << 4) | low);
    }
    if decoded.is_empty() || decoded.contains(&0) {
        bail!("the private session bus address has an invalid socket path");
    }
    Ok(PathBuf::from(OsString::from_vec(decoded)))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Checks if any live process outside bus_process_group inherits this bus address via raw byte
/// comparison, without logging or retaining paths or environment contents.
#[cfg(test)]
fn a_process_holds_address(address: &OsStr, bus_process_group: i32) -> bool {
    !matches!(
        address_holder(&bus_address_assignment(address), bus_process_group),
        Ok(None)
    )
}

fn exit_like(status: ExitStatus) -> ! {
    if let Some(code) = status.code() {
        std::process::exit(code);
    }
    std::process::exit(128 + status.signal().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_arguments_override_stock_listeners_without_changing_policy() {
        let directory = Path::new("/run/user/1000/seeddesk/bus");
        let address = filesystem_listen_address("dir", directory);
        for configuration in [None, Some(Path::new("/run/user/1000/seeddesk/bus.conf"))] {
            let arguments = daemon_arguments(configuration, &address);
            assert_eq!(
                arguments.last().unwrap(),
                "--address=unix:dir=/run/user/1000/seeddesk/bus"
            );
            assert_eq!(
                arguments
                    .iter()
                    .filter(|argument| argument.to_string_lossy().starts_with("--address="))
                    .count(),
                1
            );
            assert_eq!(
                arguments[3],
                configuration.map_or_else(
                    || OsString::from("--session"),
                    |configuration| OsString::from(format!(
                        "--config-file={}",
                        configuration.display()
                    ))
                )
            );
        }
        let escaped = filesystem_listen_address("path", Path::new("/tmp/a bus%name;socket"));
        assert_eq!(escaped, "unix:path=/tmp/a%20bus%25name%3bsocket");
        assert_eq!(
            unix_socket_from_bus_address(&escaped).unwrap(),
            Path::new("/tmp/a bus%name;socket")
        );
    }

    fn holder_args(options: &[&str]) -> Vec<OsString> {
        options
            .iter()
            .map(OsString::from)
            .chain([OsString::from("--"), OsString::from("/bin/true")])
            .collect()
    }

    fn zero_wait_policy() -> AddressWaitPolicy {
        AddressWaitPolicy {
            absence_grace: Duration::ZERO,
            observation_failure_grace: Duration::ZERO,
            scan_interval: Duration::ZERO,
        }
    }

    fn test_uid() -> u32 {
        // SAFETY: getuid always succeeds and reads no memory.
        unsafe { libc::getuid() }
    }

    #[test]
    fn socket_directory_options_are_absolute_and_singular() {
        let dir = "--socket-directory=/run/user/1000/seeddesk/bus";
        assert_eq!(
            holder_arguments(&holder_args(&[dir]))
                .unwrap()
                .socket_directory,
            Some(OsStr::new("/run/user/1000/seeddesk/bus"))
        );
        for prefix in ["--socket-directory=", "--socket-directory=relative"] {
            assert!(holder_arguments(&holder_args(&[prefix])).is_err());
        }
        assert!(holder_arguments(&holder_args(&[dir, dir])).is_err());
    }

    #[test]
    fn a_daemon_socket_left_after_abrupt_exit_is_removed_without_deleting_replacements() {
        use std::os::unix::net::UnixListener;
        let directory = bus_test_directory();
        let path = directory.path().join("socket");
        let listener = UnixListener::bind(&path).unwrap();
        let owned = PrivateBusSocket::pin(&path).unwrap();
        drop(listener);
        assert!(
            path.exists(),
            "closing a killed daemon's socket does not unlink it"
        );
        owned.remove();
        assert!(!path.exists());
        owned.remove();

        let original = UnixListener::bind(&path).unwrap();
        let owned = PrivateBusSocket::pin(&path).unwrap();
        fs::remove_file(&path).unwrap();
        seeddesk_atomic_file::write(&path, b"a replacement file").unwrap();
        owned.remove();
        assert_eq!(fs::read(&path).unwrap(), b"a replacement file");
        fs::remove_file(&path).unwrap();
        let replacement = UnixListener::bind(&path).unwrap();
        owned.remove();
        assert!(path.exists(), "another socket at the same name is not ours");
        drop((original, replacement));
    }

    const LIFETIME_HELPER_MODE: &str = "SEEDDESK_TEST_BUS_LIFETIME_MODE";
    const LIFETIME_HELPER_CONFIGURATION: &str = "SEEDDESK_TEST_BUS_CONFIGURATION";
    const LIFETIME_HELPER_RECEIVED: &str = "SEEDDESK_TEST_BUS_RECEIVED";
    const LIFETIME_HELPER_TIMEOUT: Duration = Duration::from_secs(45);

    /// Use a long tempdir prefix to stay outside the short X11 socket length band that returns
    /// ENOSYS under stale connection filters.
    pub(super) fn bus_test_directory() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("seeddesk-session-bus-test-")
            .tempdir()
            .unwrap()
    }

    pub(super) fn bus_configuration(directory: &Path) -> std::path::PathBuf {
        let configuration = directory.join("bus.conf");
        seeddesk_atomic_file::write(
            &configuration,
            format!(
                "<busconfig>\n\
                 <type>session</type>\n\
                 <listen>unix:path={}</listen>\n\
                 <auth>EXTERNAL</auth>\n\
                 <policy context=\"default\">\n\
                 <allow send_destination=\"*\" eavesdrop=\"true\"/>\n\
                 <allow eavesdrop=\"true\"/>\n\
                 <allow own=\"*\"/>\n\
                 </policy>\n\
                 </busconfig>\n",
                directory.join("bus").display()
            ),
        )
        .unwrap();
        configuration
    }

    #[test]
    fn service_relay_daemon_refuses_activation_environment_mutation() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let mut bus = SessionBus::start(Some(&configuration), Some(directory.path())).unwrap();
        let mut connection = Connection::open(&bus.socket, test_uid()).unwrap();
        for (path, omit_interface) in [
            (BUS_PATH, false),
            (BUS_PATH, true),
            ("/", false),
            ("/", true),
        ] {
            let mut request = Message::call(
                BUS_SERVICE,
                path,
                BUS_INTERFACE,
                "UpdateActivationEnvironment",
            )
            .with_body(vec![Value::Array {
                element: "{ss}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("LD_PRELOAD".into())),
                    Box::new(Value::Str("/untrusted/library.so".into())),
                )],
            }]);
            if omit_interface {
                request.interface = None;
            }
            let serial = connection.send(request).unwrap();
            let error = connection.await_reply(serial).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("org.freedesktop.DBus.Error.AccessDenied"),
                "{error:#}"
            );
        }
        // The ordinary bus remains usable after the refused mutation.
        let serial = connection
            .send(Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "ListNames",
            ))
            .unwrap();
        assert!(connection.await_reply(serial).is_ok());
        bus.stop();
    }

    fn run_lifetime_helper(mode: &str, directory: &Path, configure: impl FnOnce(&mut Command)) {
        let stdout_path = directory.join("lifetime-helper.stdout");
        let stderr_path = directory.join("lifetime-helper.stderr");
        let mut command = Command::new(std::env::current_exe().unwrap());
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        command
            .args([
                "--exact",
                "tests::session_bus_lifetime_helper",
                "--ignored",
                "--nocapture",
            ])
            .env(LIFETIME_HELPER_MODE, mode)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(fs::File::create(&stdout_path).unwrap()))
            .stderr(Stdio::from(fs::File::create(&stderr_path).unwrap()));
        configure(&mut command);
        let mut helper = command.spawn().unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(LIFETIME_HELPER_TIMEOUT);
        let status = loop {
            match helper.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if !seeddesk_test_seal::hang_guard::passed(deadline) => {
                    // The helper's exit is announced on its pidfd.
                    if let Ok(exit) = seeddesk_wait::Process::of_child(&helper) {
                        let _ = exit.wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
                    }
                }
                Ok(None) => {
                    let _ = helper.kill();
                    let _ = helper.wait();
                    panic!(
                        "the {mode} session-bus lifetime helper did not finish within {LIFETIME_HELPER_TIMEOUT:?}\nstdout:\n{}\nstderr:\n{}",
                        fs::read_to_string(&stdout_path).unwrap_or_default(),
                        fs::read_to_string(&stderr_path).unwrap_or_default(),
                    );
                }
                Err(error) => {
                    let _ = helper.kill();
                    let _ = helper.wait();
                    panic!("could not inspect the {mode} session-bus lifetime helper: {error}");
                }
            }
        };
        assert!(
            status.success(),
            "the {mode} session-bus lifetime helper failed ({status})\nstdout:\n{}\nstderr:\n{}",
            fs::read_to_string(stdout_path).unwrap_or_default(),
            fs::read_to_string(stderr_path).unwrap_or_default(),
        );
    }

    #[test]
    fn the_program_receives_the_bus_and_a_finished_launch_retires_it() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let received = directory.path().join("received");
        run_lifetime_helper("configured", directory.path(), |command| {
            command
                .env(LIFETIME_HELPER_CONFIGURATION, &configuration)
                .env(LIFETIME_HELPER_RECEIVED, &received);
        });
        assert!(fs::read_to_string(received).unwrap().starts_with("unix:"));
    }

    /// Runs the production lifetime path in a child process so the parent test enforces a deadline
    /// and reports a stuck observer instead of hanging the Cargo test phase.
    #[test]
    #[ignore = "invoked as the bounded session-bus lifetime child by its parent tests"]
    fn session_bus_lifetime_helper() {
        let Some(mode) = std::env::var_os(LIFETIME_HELPER_MODE) else {
            return;
        };
        if mode == "desktop-launch" {
            desktop_launch_fixture();
            return;
        }
        let (configuration, program) = match mode.to_str() {
            Some("configured") => (
                Some(PathBuf::from(
                    std::env::var_os(LIFETIME_HELPER_CONFIGURATION).unwrap(),
                )),
                vec![
                    OsString::from("/bin/sh"),
                    OsString::from("-c"),
                    OsString::from(
                        "printf %s \"$DBUS_SESSION_BUS_ADDRESS\" > \"$SEEDDESK_TEST_BUS_RECEIVED\"", // atomic-write: exempt read after the helper process exited
                    ),
                ],
            ),
            Some("standard") => (
                None,
                vec![
                    OsString::from("/bin/sh"),
                    OsString::from("-c"),
                    OsString::from("test -n \"$DBUS_SESSION_BUS_ADDRESS\""),
                ],
            ),
            _ => panic!("unknown session-bus lifetime helper mode: {mode:?}"),
        };
        let status = hold_session_bus(
            configuration.as_deref(),
            None,
            false,
            false,
            &program,
            LaunchActivation::default(),
        )
        .unwrap();
        assert!(status.success());
    }

    #[test]
    fn a_detached_process_is_found_by_the_bus_address_it_inherited() {
        let address = OsString::from(format!(
            "unix:path=/seeddesk-test-bus-{}",
            uuid::Uuid::new_v4()
        ));
        let mut command = Command::new("/bin/sleep");
        command
            .arg("infinity")
            .env(SESSION_BUS_ADDRESS_ENVIRONMENT, &address)
            .process_group(0);
        let mut process = command.spawn().unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        // SAFETY: getpgrp always succeeds and reads no memory.
        let bus_process_group = unsafe { libc::getpgrp() };
        while !a_process_holds_address(&address, bus_process_group)
            && !seeddesk_test_seal::hang_guard::passed(deadline)
        {
            // A process finishing its exec announces it to no other; look again.
            thread::yield_now();
        }
        assert!(
            a_process_holds_address(&address, bus_process_group),
            "a process which detached from its launch stopped keeping the bus it inherited"
        );
        let _ = process.kill();
        let _ = process.wait();
    }

    #[test]
    fn a_service_the_bus_activated_does_not_keep_its_own_bus_alive() {
        let address = OsString::from(format!(
            "unix:path=/seeddesk-test-bus-{}",
            uuid::Uuid::new_v4()
        ));
        // SAFETY: getpgrp always succeeds and reads no memory.
        let bus_process_group = unsafe { libc::getpgrp() };
        let mut service = Command::new("/bin/sleep")
            .arg("infinity")
            .env(SESSION_BUS_ADDRESS_ENVIRONMENT, &address)
            .spawn()
            .unwrap();
        let environment = std::path::PathBuf::from(format!("/proc/{}/environ", service.id()));
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        while !environment_holds(&environment, &bus_address_assignment(&address))
            && !seeddesk_test_seal::hang_guard::passed(deadline)
        {
            // A process finishing its exec announces it to no other; look again.
            thread::yield_now();
        }
        assert!(
            environment_holds(&environment, &bus_address_assignment(&address)),
            "the service process never exposed the bus address it inherited"
        );
        assert!(
            matches!(
                address_holder(&bus_address_assignment(&address), bus_process_group),
                Ok(None)
            ),
            "a service in the bus daemon's own process group retained that bus forever"
        );
        let _ = service.kill();
        let _ = service.wait();
    }

    #[test]
    fn the_daemon_stands_in_the_group_its_activated_services_inherit() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let mut bus = SessionBus::start(Some(&configuration), None).unwrap();
        let daemon_environment =
            std::path::PathBuf::from(format!("/proc/{}/environ", bus.child.id()));
        assert_eq!(
            process_group_for_environment(&daemon_environment),
            Some(bus.process_group),
            "the bus daemon was not placed in the group its activated services inherit"
        );
        // SAFETY: getpgrp always succeeds and reads no memory.
        assert_ne!(
            bus.process_group,
            unsafe { libc::getpgrp() },
            "the bus daemon remained in the launched program's process group"
        );
        bus.stop();
    }

    #[test]
    fn the_bus_authenticates_the_process_behind_each_live_connection() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let mut bus = SessionBus::start(Some(&configuration), None).unwrap();
        let _client = Connection::open(&bus.socket, test_uid()).unwrap();
        let processes = bus_connection_processes(&bus.socket).unwrap();
        assert!(
            processes.contains(&std::process::id()),
            "the bus did not identify the process behind a live connection: {processes:?}"
        );
        bus.stop();
    }

    #[test]
    fn a_protected_detached_bus_client_is_found_end_to_end() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let ready = directory.path().join("protected-client-ready");
        let mut bus = SessionBus::start(Some(&configuration), None).unwrap();
        let mut client = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::protected_bus_client_helper",
                "--ignored",
                "--nocapture",
            ])
            .env("SEEDDESK_TEST_BUS_SOCKET", &bus.socket)
            .env("SEEDDESK_TEST_BUS_ADDRESS", &bus.address)
            .env("SEEDDESK_TEST_BUS_READY", &ready)
            .env(SESSION_BUS_ADDRESS_ENVIRONMENT, &bus.address)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        seeddesk_wait::Changes::of(directory.path())
            .unwrap()
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                || ready.exists(),
            )
            .unwrap();
        assert!(ready.exists(), "the protected bus client never connected");
        let assignment = bus_address_assignment(&bus.address);
        let holder = inherited_bus_holder(&bus.socket, &assignment, bus.process_group).unwrap();
        assert!(
            matches!(&holder, Some(KnownHolder::Connection(identity)) if identity.pid == client.id()),
            "the authenticated connection did not recover the protected client's identity: {holder:?}"
        );
        let _ = client.kill();
        let _ = client.wait();
        bus.stop();
    }

    /// Runs only as a child of the end-to-end test above. Reusing the test
    /// binary keeps the regression independent of a language binding or a
    /// second helper artifact.
    #[test]
    #[ignore = "invoked as the protected D-Bus client by its parent test"]
    fn protected_bus_client_helper() {
        let (Some(socket), Some(address), Some(ready)) = (
            std::env::var_os("SEEDDESK_TEST_BUS_SOCKET"),
            std::env::var_os("SEEDDESK_TEST_BUS_ADDRESS"),
            std::env::var_os("SEEDDESK_TEST_BUS_READY"),
        ) else {
            return;
        };
        // Chromium protects this proc file in the same way. The bus remains
        // able to report the authenticated PID for the live connection.
        // SAFETY: prctl changes only this disposable test process.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) }, 0);
        let _connection = Connection::open(Path::new(&socket), test_uid()).unwrap();
        assert_eq!(
            std::env::var_os(SESSION_BUS_ADDRESS_ENVIRONMENT),
            Some(address)
        );
        seeddesk_atomic_file::write(ready, b"ready").unwrap();
        // Holds the connection until its parent test ends it.
        loop {
            thread::park();
        }
    }

    #[test]
    fn a_protected_connected_process_keeps_the_bus_but_its_observers_do_not() {
        let assignment = b"DBUS_SESSION_BUS_ADDRESS=unix:path=/wanted";
        let process = ProcessIdentity {
            pid: u32::MAX,
            process_group: 41,
            start_ticks: 73,
        };
        assert!(connection_evidence_holds(
            process,
            42,
            Err(io::ErrorKind::PermissionDenied),
            assignment,
        ));
        assert!(connection_evidence_holds(
            process,
            42,
            Ok(b"A=B\0DBUS_SESSION_BUS_ADDRESS=unix:path=/wanted\0"),
            assignment,
        ));
        assert!(!connection_evidence_holds(
            process,
            42,
            Ok(b"A=B\0"),
            assignment,
        ));
        assert!(!connection_evidence_holds(
            ProcessIdentity {
                process_group: 42,
                ..process
            },
            42,
            Err(io::ErrorKind::PermissionDenied),
            assignment,
        ));
        assert!(!connection_evidence_holds(
            process,
            42,
            Err(io::ErrorKind::NotFound),
            assignment,
        ));
    }

    #[test]
    fn an_observer_exclusion_ends_with_its_exact_cooperation_lease() {
        use seeddesk_core::socket_end::{end_socket, EndOnDrop};
        use std::{os::unix::net::UnixStream, sync::Arc};
        let pid = std::process::id();
        let identity =
            seeddesk_core::process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)
                .unwrap()
                .unwrap();
        let (stream, peer) = UnixStream::pair().unwrap();
        let lease = Arc::new(EndOnDrop::new(stream));
        let observer = AuthenticatedObserver::pin(identity, Arc::downgrade(&lease)).unwrap();
        assert!(observer.current());
        end_socket(&peer);
        assert!(
            !observer.current(),
            "broker revocation ends the observer exclusion"
        );
        let (stream, _peer) = UnixStream::pair().unwrap();
        let lease = Arc::new(EndOnDrop::new(stream));
        let observer = AuthenticatedObserver::pin(identity, Arc::downgrade(&lease)).unwrap();
        assert!(observer.current());
        drop(lease);
        assert!(
            !observer.current(),
            "the observer never retains its own lease"
        );
    }

    #[test]
    fn an_authenticated_observer_cannot_retain_a_bus_after_its_last_real_client() {
        let assignment = b"DBUS_SESSION_BUS_ADDRESS=unix:path=/wanted";
        let host = ProcessIdentity {
            pid: u32::MAX,
            process_group: 41,
            start_ticks: 73,
        };
        let observers = [seeddesk_core::process_facts::ProcessReference {
            pid: host.pid,
            start_ticks: host.start_ticks,
        }];
        let holds = |process| {
            connection_evidence_holds_observed(
                process,
                42,
                Err(io::ErrorKind::PermissionDenied),
                assignment,
                &observers,
            )
        };
        assert!(!holds(host));
        let real = ProcessIdentity {
            pid: host.pid - 1,
            ..host
        };
        assert!(
            holds(real),
            "another protected client retains its existing evidence"
        );
        assert!(
            holds(ProcessIdentity {
                start_ticks: host.start_ticks + 1,
                ..host
            }),
            "a reused observer PID has no observer authority"
        );
        let remaining = [host].into_iter().find(|process| holds(*process));
        assert!(
            remaining.is_none(),
            "the last real client's exit leaves no owning connection"
        );
        wait_until_address_is_unheld_with(
            assignment,
            42,
            zero_wait_policy(),
            || Ok(false),
            || Ok(remaining.map(KnownHolder::Connection)),
        )
        .unwrap();
    }

    #[test]
    fn repeated_observation_failures_expire_and_preserve_the_first_error() {
        let attempts = std::cell::Cell::new(0_u32);
        let error = wait_until_address_is_unheld_with(
            b"DBUS_SESSION_BUS_ADDRESS=unix:path=/unused",
            42,
            AddressWaitPolicy {
                absence_grace: Duration::ZERO,
                observation_failure_grace: Duration::from_millis(5),
                scan_interval: Duration::from_millis(1),
            },
            || Ok(false),
            || {
                let attempt = attempts.get();
                attempts.set(attempt + 1);
                if attempt == 0 {
                    Err(anyhow::anyhow!("first observation failure"))
                } else {
                    Err(anyhow::anyhow!("later observation failure"))
                }
            },
        )
        .unwrap_err();
        assert!(attempts.get() >= 2);
        let message = format!("{error:#}");
        assert!(message.contains("repeatedly could not determine"));
        assert!(message.contains("first observation failure"));
        assert!(!message.contains("later observation failure"));
    }

    #[test]
    fn an_exited_daemon_still_retires_helpers_and_cleanup_runs_only_once() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(BUS_STOP);
        let mut stopped = false;
        let signals = std::cell::RefCell::new(Vec::new());
        let waits = std::cell::Cell::new(0);
        assert!(stop_service_group(
            &mut stopped,
            |signal| signals.borrow_mut().push((signal, clock.elapsed())),
            || (true, Some(vec![42])),
            |_, _| {
                waits.set(waits.get() + 1);
                clock.advance(BUS_STOP_TIMEOUT);
            }
        ));
        assert_eq!(waits.get(), 1);
        assert_eq!(signals.borrow()[0].0, libc::SIGTERM);
        assert_eq!(signals.borrow()[1], (libc::SIGKILL, BUS_STOP_TIMEOUT));
        for _ in 0..2 {
            assert!(!stop_service_group(
                &mut stopped,
                |_| panic!("already stopped"),
                || panic!("already stopped"),
                |_, _| panic!("already stopped")
            ));
        }
        assert_eq!(signals.borrow().len(), 2);
        let mut stopped = false;
        assert!(stop_service_group(
            &mut stopped,
            |_| {},
            || (true, Some(Vec::new())),
            |_, _| panic!("the zombie alone requires no wait")
        ));
        let mut stopped = false;
        assert!(stop_service_group(
            &mut stopped,
            |_| {},
            || (true, None),
            |_, _| clock.advance(BUS_STOP_TIMEOUT)
        ));
    }

    #[test]
    fn an_exited_bus_ends_the_lifetime_wait_before_observation() {
        let observer_called = std::cell::Cell::new(false);
        let error = wait_until_address_is_unheld_with(
            b"DBUS_SESSION_BUS_ADDRESS=unix:path=/unused",
            42,
            zero_wait_policy(),
            || Ok(true),
            || {
                observer_called.set(true);
                Ok(None)
            },
        )
        .unwrap_err();
        assert!(!observer_called.get());
        assert!(format!("{error:#}").contains("private session bus exited"));
    }

    #[test]
    fn a_proven_live_holder_is_not_subject_to_the_observation_failure_budget() {
        let status_checks = std::cell::Cell::new(0_u32);
        let observations = std::cell::Cell::new(0_u32);
        let identity = local_process_identity().unwrap();
        let error = wait_until_address_is_unheld_with(
            b"DBUS_SESSION_BUS_ADDRESS=unix:path=/unused",
            42,
            zero_wait_policy(),
            || {
                let check = status_checks.get();
                status_checks.set(check + 1);
                Ok(check >= 3)
            },
            || {
                observations.set(observations.get() + 1);
                Ok(Some(KnownHolder::Connection(identity)))
            },
        )
        .unwrap_err();
        assert_eq!(observations.get(), 1);
        assert!(status_checks.get() >= 4);
        assert!(format!("{error:#}").contains("private session bus exited"));
    }

    #[test]
    fn a_proc_stat_command_name_cannot_shift_the_lifetime_fields() {
        let identity = process_identity_from_stat(
            71,
            b"71 (a name ) with spaces) S 1 29 29 0 -1 0 0 0 0 0 0 0 0 0 0 0 1 0 987654",
        )
        .unwrap();
        assert_eq!(
            identity,
            ProcessIdentity {
                pid: 71,
                process_group: 29,
                start_ticks: 987_654,
            }
        );
    }

    #[test]
    fn a_proc_mount_from_another_pid_namespace_is_rejected() {
        let stat = b"71 (a process) S 1 29 29 0 -1 0 0 0 0 0 0 0 0 0 0 0 1 0 987654";
        assert!(process_identity_from_stat(72, stat).is_none());
        let error = local_process_identity_from_stat(72, 29, stat).unwrap_err();
        assert!(format!("{error:#}").contains("different PID namespaces"));
    }

    #[test]
    fn a_bus_pid_from_another_identity_domain_is_rejected() {
        validate_bus_process_id(71, 71).unwrap();
        let error = validate_bus_process_id(72, 71).unwrap_err();
        assert!(format!("{error:#}").contains("different PID namespaces"));
    }

    #[test]
    fn the_printed_bus_address_yields_its_exact_filesystem_socket() {
        assert_eq!(
            unix_socket_from_bus_address("unix:path=/tmp/a%20bus,guid=1234").unwrap(),
            PathBuf::from("/tmp/a bus")
        );
        assert!(unix_socket_from_bus_address("unix:abstract=a-bus").is_err());
        assert!(unix_socket_from_bus_address("unix:path=/tmp/%xx").is_err());
    }

    #[test]
    fn application_bus_names_become_the_standard_object_paths() {
        assert!(valid_dbus_application_name("org.example.Reader"));
        assert!(valid_dbus_application_name("org.example.Reader-Next"));
        assert!(!valid_dbus_application_name("org..Reader"));
        assert!(!valid_dbus_application_name("org.example.7Reader"));
        assert_eq!(
            dbus_application_object_path("org.example.Reader-Next"),
            "/org/example/Reader_Next"
        );
    }

    #[test]
    fn a_dbus_activation_takes_an_action_or_an_open_uri_and_nothing_else() {
        assert_eq!(dbus_activation_extras(&[]).unwrap(), (None, None));
        assert_eq!(
            dbus_activation_extras(&[OsString::from("new-window")]).unwrap(),
            (Some("new-window"), None)
        );
        assert_eq!(
            dbus_activation_extras(&[OsString::from("--open-uri=file:///home/a/b%20c.txt")])
                .unwrap(),
            (None, Some("file:///home/a/b%20c.txt"))
        );
        assert_eq!(
            dbus_activation_extras(&[
                OsString::from("--open-uri=file:///x"),
                OsString::from("act"),
            ])
            .unwrap(),
            (Some("act"), Some("file:///x"))
        );
        assert!(dbus_activation_extras(&[OsString::from("--open-uri=")]).is_err());
        assert!(dbus_activation_extras(&[OsString::from("--open-uri=a\nb")]).is_err());
        assert!(dbus_activation_extras(&[
            OsString::from("--open-uri=file:///x"),
            OsString::from("--open-uri=file:///y"),
        ])
        .is_err());
        assert!(dbus_activation_extras(&[OsString::from("a"), OsString::from("b")]).is_err());
        assert!(dbus_activation_extras(&[OsString::from("bad/action")]).is_err());
    }

    #[test]
    fn each_opener_refusal_says_what_went_wrong_and_where_to_change_it() {
        let nothing = open_failure(Some(3), Some("x-scheme-handler/https"), None);
        assert!(nothing.contains("https: links"), "{nothing}");
        assert!(nothing.contains("mimeapps.list"), "{nothing}");

        let broken = open_failure(Some(4), Some("application/pdf"), Some("reader.desktop"));
        assert!(broken.contains("reader.desktop"), "{broken}");
        assert!(broken.contains("application/pdf files"), "{broken}");
        assert!(broken.contains("mimeapps.list"), "{broken}");

        // A choice this desktop could not name still reports the removal
        // rather than blaming the opener.
        let unnamed = open_failure(Some(4), Some("text/plain"), None);
        assert!(unnamed.contains("would not start"), "{unnamed}");
        assert!(unnamed.contains("mimeapps.list"), "{unnamed}");

        assert!(open_failure(Some(2), None, None).contains("no longer there"));
        assert!(open_failure(None, None, None).contains("ended unexpectedly"));
    }

    /// The report record is the toolkit's format, and a long explanation is
    /// cut to fit it without splitting a character.
    #[test]
    fn an_open_report_record_is_versioned_and_bounded() {
        assert_eq!(
            open_report_record(None),
            [OPEN_REPORT_VERSION, OPEN_REPORT_OPENED]
        );
        let short = open_report_record(Some("Nothing is set to open https: links."));
        assert_eq!(&short[..2], [OPEN_REPORT_VERSION, OPEN_REPORT_FAILED]);
        assert_eq!(&short[2..], b"Nothing is set to open https: links.");
        let long = "ä".repeat(OPEN_REPORT_MAX_BYTES);
        let record = open_report_record(Some(&long));
        assert!(record.len() <= OPEN_REPORT_MAX_BYTES);
        assert!(record.len() >= OPEN_REPORT_MAX_BYTES - 3);
        assert!(std::str::from_utf8(&record[2..]).is_ok());
    }

    /// Only a Unix `SOCK_SEQPACKET` socket is taken as the report socket, and
    /// taking it makes it close-on-exec.
    #[test]
    fn only_a_seqpacket_socket_is_taken_as_the_open_report() {
        for refused in ["", "0", "2", "-4", "+5", "3x", " 3"] {
            assert_eq!(open_report_descriptor(Some(OsStr::new(refused))), None);
        }
        assert_eq!(open_report_descriptor(None), None);
        assert_eq!(open_report_descriptor(Some(OsStr::new("3"))), Some(3));
        assert_eq!(open_report_descriptor(Some(OsStr::new("17"))), Some(17));

        let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(open_report_socket(stream.as_raw_fd()).is_none());
        let file = fs::File::open("/dev/null").unwrap();
        assert!(open_report_socket(file.as_raw_fd()).is_none());

        let mut ends = [0; 2];
        // SAFETY: `ends` has room for the two descriptors socketpair writes.
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, ends.as_mut_ptr(),) },
            0
        );
        // SAFETY: socketpair returned these two new descriptors to this test.
        let peer = unsafe { OwnedFd::from_raw_fd(ends[1]) };
        let report = open_report_socket(ends[0]).expect("a seqpacket socket is a report");
        // SAFETY: F_GETFD only reads the descriptor's flags.
        let flags = unsafe { libc::fcntl(report.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        send_open_report(&report, Some("That program would not start."));
        let mut received = [0; 64];
        // SAFETY: the buffer is `received`, of the length passed.
        let length = unsafe {
            libc::recv(
                peer.as_raw_fd(),
                received.as_mut_ptr().cast::<libc::c_void>(),
                received.len(),
                libc::MSG_DONTWAIT,
            )
        };
        assert_eq!(
            &received[..usize::try_from(length).unwrap()],
            open_report_record(Some("That program would not start.")).as_slice()
        );
        drop(peer);
        // A reader that has gone is no reason to fail or to raise SIGPIPE.
        send_open_report(&report, None);
    }

    #[test]
    fn a_kind_of_thing_is_named_the_way_a_person_would_say_it() {
        assert_eq!(readable_kind("x-scheme-handler/mailto"), "mailto: links");
        assert_eq!(readable_kind("image/png"), "image/png files");
    }

    #[test]
    fn only_a_seeddesk_association_names_a_repository_app() {
        assert_eq!(
            seeddesk_application_for("seeddesk-paint.desktop"),
            Some("paint")
        );
        assert_eq!(
            seeddesk_application_for("seeddesk-flow-editor.desktop"),
            Some("flow-editor")
        );
        assert_eq!(
            seeddesk_application_for("seeddesk-viewer.photos.desktop"),
            Some("viewer.photos")
        );
        assert_eq!(
            seeddesk_application_for("seeddesk-viewer.our-apps_2.example.desktop"),
            Some("viewer.our-apps_2.example")
        );
        assert_eq!(seeddesk_application_for("org.gnome.Loupe.desktop"), None);
        assert_eq!(seeddesk_application_for("seeddesk-.desktop"), None);
        assert_eq!(seeddesk_application_for("seeddesk-Paint.desktop"), None);
        assert_eq!(seeddesk_application_for("seeddesk-a/b.desktop"), None);
        assert_eq!(seeddesk_application_for("seeddesk-paint"), None);
        assert_eq!(seeddesk_application_for("seeddesk-viewer..desktop"), None);
        assert_eq!(
            seeddesk_application_for("seeddesk-viewer..photos.desktop"),
            None
        );
        assert_eq!(
            seeddesk_application_for("seeddesk-viewer.-photos.desktop"),
            None
        );
        assert_eq!(
            seeddesk_application_for("seeddesk-viewer.Photos.desktop"),
            None
        );
        assert_eq!(
            seeddesk_application_for(&format!("seeddesk-{}.desktop", "a".repeat(49))),
            None
        );
        assert_eq!(
            seeddesk_application_for(&format!("seeddesk-{}.photos.desktop", "a".repeat(49))),
            None
        );
        assert_eq!(
            seeddesk_application_for(&format!("seeddesk-viewer.{}.desktop", "a".repeat(65))),
            None
        );

        assert_eq!(
            parse_seeddesk_open_reply(
                br#"{"result":"opened","version":1,"application":"Viewer","took_file":true}"#
            )
            .unwrap(),
            SeedDeskOpenOutcome::Opened
        );
        assert_eq!(
            parse_seeddesk_open_reply(
                br#"{"result":"unavailable","version":1,"reason":"That SeedDesk app is no longer available."}"#
            )
            .unwrap(),
            SeedDeskOpenOutcome::Unavailable("That SeedDesk app is no longer available.".to_owned())
        );
        assert!(parse_seeddesk_open_reply(br#"{"result":"unexpected"}"#).is_err());
    }

    #[test]
    fn resource_schemes_and_local_file_uris_are_bounded_and_unambiguous() {
        assert_eq!(
            resource_scheme(OsStr::new("HTTPS://example.invalid/a")),
            Some(("HTTPS", "HTTPS://example.invalid/a"))
        );
        assert!(resource_scheme(OsStr::new("7bad:value")).is_none());
        assert_eq!(
            local_file_uri_path("file:///home/person/a%20note.txt"),
            Some(PathBuf::from("/home/person/a note.txt"))
        );
        assert_eq!(
            local_file_uri_path("FILE://localhost/tmp/%FF"),
            Some(PathBuf::from(OsString::from_vec(b"/tmp/\xff".to_vec())))
        );
        assert!(local_file_uri_path("file://another-machine/tmp/a").is_none());
        assert!(local_file_uri_path("file:///tmp/a?query").is_none());
        assert!(local_file_uri_path("file:///tmp/%00").is_none());
        assert!(local_file_uri_path("file:///tmp/%xx").is_none());
    }

    #[test]
    fn a_default_that_runs_its_file_is_asked_about_instead() {
        let directory = bus_test_directory();
        let applications = directory.path().join("applications");
        fs::create_dir(&applications).unwrap();
        let entry = |name: &str, text: &str| {
            seeddesk_atomic_file::write(applications.join(name), text).unwrap();
        };
        entry(
            "wine-extension-hlp.desktop",
            "[Desktop Entry]\nType=Application\nName=Wine Help\n\
             MimeType=application/winhlp;\n\
             Exec=env \"WINEPREFIX=/home/person/.wine\" wine start /ProgIDOpen \"hlpfile\" %f\n\
             NoDisplay=true\nStartupNotify=true\n",
        );
        entry(
            "runtime.desktop",
            "[Desktop Entry]\nType=Application\nName=Runtime\nExec=mono %f\n",
        );
        entry(
            "viewer.desktop",
            "[Desktop Entry]\nType=Application\nName=Viewer\nExec=viewer %f\n",
        );
        // The desktop starts its own app for such an identity, never an entry.
        entry(
            "seeddesk-paint.desktop",
            "[Desktop Entry]\nType=Application\nName=Paint\nExec=wine %f\n",
        );
        let databases = file_type::Databases::new(None, vec![directory.path().to_owned()]);
        let judged = |default: &str| runs_when_opened(false, default.to_owned(), &databases);
        assert!(!file_type::runs_when_opened(
            "application/winhlp",
            &databases
        ));
        for asked in ["wine-extension-hlp.desktop", "runtime.desktop"] {
            assert_eq!(judged(asked), (true, String::new()), "{asked}");
        }
        for kept in ["viewer.desktop", "seeddesk-paint.desktop", ""] {
            assert_eq!(judged(kept), (false, kept.to_owned()), "{kept}");
        }
        assert_eq!(
            runs_when_opened(true, "viewer.desktop".to_owned(), &databases),
            (true, String::new()),
            "its type alone is enough"
        );
    }

    #[test]
    fn only_a_regular_bounded_dbus_application_entry_is_accepted() {
        let directory = bus_test_directory();
        let entry = directory.path().join("reader.desktop");
        seeddesk_atomic_file::write(
            &entry,
            "[Desktop Entry]\nType=Application\nDBusActivatable=true\n",
        )
        .unwrap();
        assert!(desktop_entry_is_dbus_activatable(&entry).unwrap());
        seeddesk_atomic_file::write(
            &entry,
            "[Desktop Entry]\nType=Application\nDBusActivatable=true\nHidden=true\n",
        )
        .unwrap();
        assert!(!desktop_entry_is_dbus_activatable(&entry).unwrap());
        seeddesk_atomic_file::write(
            &entry,
            "[Desktop Entry]\nType=Application\nDBusActivatable=true\nDBusActivatable=true\n",
        )
        .unwrap();
        assert!(!desktop_entry_is_dbus_activatable(&entry).unwrap());
        seeddesk_atomic_file::write(&entry, vec![b'x'; MAX_DESKTOP_ENTRY_BYTES as usize + 1])
            .unwrap();
        assert!(!desktop_entry_is_dbus_activatable(&entry).unwrap());
    }

    #[test]
    fn activation_platform_data_uses_standard_names_and_variants() {
        let data = activation_platform_data(Some("opaque-token"), Some("startup-proof"));
        assert_eq!(data.signature(), "a{sv}");
        assert_eq!(
            data.entry("activation-token").and_then(Value::as_str),
            Some("opaque-token")
        );
        assert_eq!(
            data.entry("desktop-startup-id").and_then(Value::as_str),
            Some("startup-proof")
        );
        assert!(valid_activation_token("opaque-token"));
        assert!(!valid_activation_token("line\nbreak"));
        assert!(!valid_activation_token(
            &"x".repeat(MAX_ACTIVATION_TOKEN_BYTES + 1)
        ));

        let open = open_application_body(
            "file:///home/person/a%20note.txt".to_owned(),
            Some("opaque-token"),
            Some("startup-proof"),
        );
        assert_eq!(open.len(), 2);
        assert_eq!(open[0].signature(), "as");
        assert_eq!(
            open[0].as_array().unwrap().first().and_then(Value::as_str),
            Some("file:///home/person/a%20note.txt")
        );
        assert_eq!(open[1].signature(), "a{sv}");
        assert_eq!(
            open[1].entry("activation-token").and_then(Value::as_str),
            Some("opaque-token")
        );
    }

    #[test]
    fn a_dbus_only_user_default_preserves_open_activation_platform_data() {
        use seeddesk_core::associations::{Scope, Snapshot, Source};
        let directory = bus_test_directory();
        let entry = directory.path().join("org.example.Reader.desktop");
        seeddesk_atomic_file::write(
            &entry,
            "[Desktop Entry]\nType=Application\nDBusActivatable=true\n",
        )
        .unwrap();
        let settings = directory.path().join("seeddesk-mimeapps.list");
        seeddesk_atomic_file::write(
            &settings,
            "[Default Applications]\ntext/plain=org.example.Reader.desktop;\n",
        )
        .unwrap();
        let sources = [Source {
            path: settings,
            scope: Scope::UserDesktop,
        }];
        let resolution = Snapshot::of(&sources).resolve("text/plain");
        assert_eq!(resolution.user_scope, Some(Scope::UserDesktop));
        let association = ResourceAssociation {
            mime_type: "text/plain".into(),
            uri: "file:///home/person/a%20note.txt".into(),
            local_path: Some("/home/person/a note.txt".into()),
            default_id: association_default("text/plain", &resolution, || {
                panic!("a D-Bus-only user choice must not require a legacy Exec resolver")
            })
            .unwrap(),
            runs_when_opened: false,
        };
        let (service, uri) = dbus_handler_entry(&association, &entry).unwrap().unwrap();
        assert_eq!(service, "org.example.Reader");
        assert_eq!(uri, association.uri);
        let open = open_application_body(uri, Some("exact-input-token"), Some("startup-proof"));
        assert_eq!(
            open[0].as_array().unwrap()[0].as_str(),
            Some(association.uri.as_str())
        );
        assert_eq!(
            open[1].entry("activation-token").and_then(Value::as_str),
            Some("exact-input-token")
        );
        assert_eq!(
            open[1].entry("desktop-startup-id").and_then(Value::as_str),
            Some("startup-proof")
        );
    }

    #[test]
    fn an_explicit_empty_default_never_falls_through_to_a_system_handler() {
        use seeddesk_core::associations::{Scope, Snapshot, Source};
        let directory = bus_test_directory();
        let user = directory.path().join("user-mimeapps.list");
        let system = directory.path().join("system-mimeapps.list");
        seeddesk_atomic_file::write(&user, "[Default Applications]\ntext/plain=\n").unwrap();
        seeddesk_atomic_file::write(
            &system,
            "[Default Applications]\ntext/plain=vendor.desktop;\n",
        )
        .unwrap();
        let sources = [
            Source {
                path: user.clone(),
                scope: Scope::User,
            },
            Source {
                path: system,
                scope: Scope::System,
            },
        ];
        let empty = Snapshot::of(&sources).resolve("text/plain");
        assert_eq!(empty.user_choice.as_deref(), Some(""));
        assert_eq!(empty.origin.as_ref().unwrap().scope, Scope::User);
        let error = association_default("text/plain", &empty, || {
            panic!("an explicit empty choice must not become a vendor default")
        })
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Nothing on this machine is set to open"));
        seeddesk_atomic_file::write(&user, "[Default Applications]\n").unwrap();
        let absent = Snapshot::of(&sources).resolve("text/plain");
        assert_eq!(absent.user_choice, None);
        assert_eq!(absent.origin.as_ref().unwrap().scope, Scope::System);
        assert_eq!(
            association_default("text/plain", &absent, || Ok("vendor.desktop".into())).unwrap(),
            "vendor.desktop"
        );
    }

    #[test]
    fn an_existing_dbus_application_is_found_on_its_earlier_private_bus() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        let mut bus = SessionBus::start(Some(&configuration), Some(directory.path())).unwrap();
        let uid = test_uid();
        let mut owner = Connection::open(&bus.socket, uid).unwrap();
        let reply = bus_call(
            &mut owner,
            "RequestName",
            vec![
                Value::Str("org.example.Reader".to_owned()),
                Value::Uint32(0),
            ],
        )
        .unwrap();
        assert_eq!(reply.body, vec![Value::Uint32(1)]);

        let found = existing_dbus_application_bus(
            &directory.path().join("a-fresh-bus"),
            "org.example.Reader",
            uid,
        );
        assert!(found.is_some(), "the existing well-known name was missed");
        assert!(existing_dbus_application_bus(
            &directory.path().join("a-fresh-bus"),
            "org.example.SomeoneElse",
            uid,
        )
        .is_none());
        drop(found);
        drop(owner);
        bus.stop();
    }

    /// Starting an application is given no deadline here, however slowly it
    /// takes its name: the bus gives up by its own start limit.
    #[test]
    fn starting_a_payload_service_is_given_no_deadline() {
        let directory = bus_test_directory();
        let configuration = bus_configuration(directory.path());
        // The bus starts only a name some service file provides, even when the
        // name is already owned, as it is here.
        let services = directory.path().join("services");
        fs::create_dir(&services).unwrap();
        seeddesk_atomic_file::write(
            services.join("org.example.Reader.service"),
            "[D-BUS Service]\nName=org.example.Reader\nExec=/bin/false\n",
        )
        .unwrap();
        let contents = fs::read_to_string(&configuration).unwrap().replace(
            "</busconfig>",
            &format!(
                "<servicedir>{}</servicedir></busconfig>",
                services.display()
            ),
        );
        seeddesk_atomic_file::write(&configuration, contents).unwrap();
        let mut bus = SessionBus::start(Some(&configuration), Some(directory.path())).unwrap();
        let uid = test_uid();
        let mut owner = Connection::open(&bus.socket, uid).unwrap();
        bus_call(
            &mut owner,
            "RequestName",
            vec![
                Value::Str("org.example.Reader".to_owned()),
                Value::Uint32(0),
            ],
        )
        .unwrap();
        let mut launch = Connection::open(&bus.socket, uid).unwrap();
        let patience = seeddesk_core::clock::patience::observe();
        start_payload_service(&mut launch, "org.example.Reader").unwrap();
        assert_eq!(
            patience.given(seeddesk_core::clock::Watchdog::named("dbus.reply")),
            [],
            "a start that may be slow was given a deadline"
        );
        bus.stop();
    }

    #[test]
    fn a_launch_without_the_desktops_configuration_still_names_its_program() {
        let arguments = holder_args(&[]);
        let parsed = holder_arguments(&arguments).unwrap();
        assert!(parsed.configuration.is_none());
        assert!(!parsed.document_services);
        assert!(!parsed.session_services);
        assert!(parsed.successful_program_exit.is_none());
        assert_eq!(parsed.program, [OsString::from("/bin/true")]);
    }

    #[test]
    fn one_declared_program_exit_is_success_without_hiding_a_real_signal() {
        let arguments = [
            OsString::from("--config-file=/tmp/bus.conf"),
            OsString::from(DOCUMENT_SERVICES_ARGUMENT),
            OsString::from(SESSION_SERVICES_ARGUMENT),
            OsString::from(format!("{SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX}137")),
            OsString::from("--"),
            OsString::from("/bin/false"),
        ];
        let parsed = holder_arguments(&arguments).unwrap();
        assert_eq!(parsed.configuration, Some(OsStr::new("/tmp/bus.conf")));
        assert!(parsed.document_services);
        assert!(parsed.session_services);
        assert_eq!(parsed.successful_program_exit, Some(137));
        assert_eq!(parsed.program, [OsString::from("/bin/false")]);

        assert!(program_status_succeeded(
            ExitStatus::from_raw(137 << 8),
            parsed.successful_program_exit,
        ));
        assert!(!program_status_succeeded(
            ExitStatus::from_raw(137 << 8),
            None,
        ));
        assert!(!program_status_succeeded(
            ExitStatus::from_raw(libc::SIGKILL),
            parsed.successful_program_exit,
        ));
        assert!(!program_status_succeeded(
            ExitStatus::from_raw(7 << 8),
            parsed.successful_program_exit,
        ));
    }

    #[test]
    fn an_installed_programs_own_exit_status_is_recorded_rather_than_reported_as_a_crash() {
        let arguments = [
            OsString::from(INSTALLED_PROGRAM_ARGUMENT),
            OsString::from("--"),
            OsString::from("/bin/sh"),
        ];
        let parsed = holder_arguments(&arguments).unwrap();
        assert!(parsed.installed_program);
        assert_eq!(
            installed_program_chosen_status(ExitStatus::from_raw(255 << 8), true),
            Some(255)
        );
        assert_eq!(
            installed_program_chosen_status(ExitStatus::from_raw(1 << 8), true),
            Some(1)
        );
        // A crash is not a choice, and is passed on as the holder's ending.
        for signal in [libc::SIGSEGV, libc::SIGABRT, libc::SIGKILL] {
            assert_eq!(
                installed_program_chosen_status(ExitStatus::from_raw(signal), true),
                None
            );
        }
        // Every other launch, SeedDesk's own apps among them, keeps its status.
        assert!(
            !holder_arguments(&holder_args(&[]))
                .unwrap()
                .installed_program
        );
        assert_eq!(
            installed_program_chosen_status(ExitStatus::from_raw(255 << 8), false),
            None
        );
        assert!(holder_arguments(&holder_args(&[
            INSTALLED_PROGRAM_ARGUMENT,
            INSTALLED_PROGRAM_ARGUMENT,
        ]))
        .is_err());
    }

    #[test]
    fn successful_program_exit_options_are_closed_and_singular() {
        for value in ["", "0", "256", "signal-nine"] {
            let option = format!("{SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX}{value}");
            assert!(
                holder_arguments(&holder_args(&[&option])).is_err(),
                "accepted {value:?}"
            );
        }
        let first = format!("{SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX}137");
        let second = format!("{SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX}143");
        assert!(holder_arguments(&holder_args(&[&first, &second])).is_err());
    }

    #[test]
    fn document_services_require_one_desktop_configuration() {
        for argument in [DOCUMENT_SERVICES_ARGUMENT, SESSION_SERVICES_ARGUMENT] {
            assert!(holder_arguments(&holder_args(&[argument])).is_err());
            assert!(holder_arguments(&holder_args(&[
                "--config-file=/tmp/bus.conf",
                argument,
                argument,
            ]))
            .is_err());
        }
    }

    #[test]
    fn deny_keyring_option_is_parsed_and_singular() {
        assert!(!holder_arguments(&holder_args(&[])).unwrap().deny_keyring);
        assert!(
            holder_arguments(&holder_args(&[DENY_KEYRING_ARGUMENT]))
                .unwrap()
                .deny_keyring
        );
        assert!(holder_arguments(&holder_args(&[
            DENY_KEYRING_ARGUMENT,
            DENY_KEYRING_ARGUMENT,
        ]))
        .is_err());
    }

    #[test]
    fn a_sandboxed_launch_is_registered_never_cooperates_and_names_its_bus_places() {
        let arguments = |options: &[&str]| {
            options
                .iter()
                .map(OsString::from)
                .chain([OsString::from("--"), OsString::from("/usr/bin/bwrap")])
                .collect::<Vec<_>>()
        };
        let sandboxed = arguments(&[
            "--socket-directory=/run/seeddesk/launches/1f/bus",
            "--sandbox-config-file=/run/user/1000/seeddesk/catalog/sandbox-bus.conf",
            "--app-sandbox=/run/seeddesk/launches/1f-sandbox",
            COOPERATION_DISABLED_ARGUMENT,
            REQUIRE_BUS_REGISTRATION_ARGUMENT,
        ]);
        let parsed = holder_arguments(&sandboxed).unwrap();
        assert_eq!(
            parsed.app_sandbox,
            Some(OsStr::new("/run/seeddesk/launches/1f-sandbox"))
        );
        assert_eq!(
            parsed.sandbox_configuration,
            Some(OsStr::new(
                "/run/user/1000/seeddesk/catalog/sandbox-bus.conf"
            ))
        );
        assert!(parsed.require_bus_registration && parsed.cooperation_disabled);

        assert!(
            holder_arguments(&arguments(&[REQUIRE_BUS_REGISTRATION_ARGUMENT]))
                .unwrap()
                .require_bus_registration
        );
        assert!(holder_arguments(&arguments(&[
            REQUIRE_BUS_REGISTRATION_ARGUMENT,
            REQUIRE_BUS_REGISTRATION_ARGUMENT,
        ]))
        .is_err());
        for missing in [
            REQUIRE_BUS_REGISTRATION_ARGUMENT,
            COOPERATION_DISABLED_ARGUMENT,
            "--sandbox-config-file=/run/user/1000/seeddesk/catalog/sandbox-bus.conf",
            "--socket-directory=/run/seeddesk/launches/1f/bus",
        ] {
            let options = sandboxed
                .iter()
                .filter(|argument| *argument != missing)
                .cloned()
                .collect::<Vec<_>>();
            assert!(holder_arguments(&options).is_err(), "{missing}");
        }
        let mut cooperating = sandboxed.clone();
        cooperating.insert(
            0,
            OsString::from("--cooperation-registry=/run/user/1000/seeddesk/cooperation.json"),
        );
        assert!(holder_arguments(&cooperating).is_err());
        let mut relative = sandboxed.clone();
        relative[2] = OsString::from("--app-sandbox=launches/1f-sandbox");
        assert!(holder_arguments(&relative).is_err());
    }

    #[test]
    fn a_launch_without_the_desktops_configuration_gets_a_standard_private_bus() {
        let directory = bus_test_directory();
        run_lifetime_helper("standard", directory.path(), |command| {
            command.env(
                TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
                directory.path().join("standard-bus"),
            );
        });
    }

    /// Verifies the sandboxed file-type check uses the provided MIME databases rather than the
    /// process's own, and fails immediately on missing files instead of falling back to another
    /// opener.
    #[test]
    fn a_file_type_comes_from_the_sandboxed_check_by_its_real_name() {
        use file_type::Databases;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.md");
        seeddesk_atomic_file::write(&path, b"Plain words.\n").unwrap();
        let system = Databases::new(None, vec!["/usr/share".into()]);
        assert_eq!(
            query_file_type_in(&path, &system, &seeddesk_wait::Forever).unwrap(),
            "text/markdown"
        );
        let none = Databases::new(None, Vec::new());
        assert_eq!(
            query_file_type_in(&path, &none, &seeddesk_wait::Forever).unwrap(),
            "text/plain"
        );
        let absent = query_file_type_in(
            &directory.path().join("absent"),
            &system,
            &seeddesk_wait::Forever,
        )
        .unwrap_err();
        assert_eq!(absent.to_string(), "That file is no longer there.");
    }

    /// What `gio mime` names is what GLib's own lookup picks: an installed
    /// default after an uninstalled one, associations the person added, and
    /// none for a program their removed associations take back.
    #[test]
    fn gio_names_the_program_glib_would_open_a_file_with() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = |name: &str, claims: bool| {
            let mut text =
                format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/bin/true %f\n");
            if claims {
                text.push_str("MimeType=application/x-seeddesk-test;\n");
            }
            seeddesk_atomic_file::write(
                root.join(format!("data/applications/{name}.desktop")),
                text,
            )
            .unwrap();
        };
        fs::create_dir_all(root.join("data/applications")).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        entry("installed", false);
        entry("added", false);
        entry("claims", true);
        // GLib finds which programs claim a type through each directory's
        // cache of their MimeType lines, which a machine's package tools keep.
        seeddesk_atomic_file::write(
            root.join("data/applications/mimeinfo.cache"),
            "[MIME Cache]\napplication/x-seeddesk-test=claims.desktop;\n",
        )
        .unwrap();
        let lookup = |mimeapps: &str| {
            seeddesk_atomic_file::write(root.join("config/mimeapps.list"), mimeapps).unwrap();
            let mut gio = Command::new(GIO_PATH);
            gio.env_clear()
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", root.join("config"))
                .env("XDG_CONFIG_DIRS", root.join("absent"))
                .env("XDG_DATA_HOME", root.join("data"))
                .env("XDG_DATA_DIRS", root.join("absent"));
            query_gio_default(gio, "application/x-seeddesk-test", &seeddesk_wait::Forever).unwrap()
        };
        assert_eq!(lookup(""), Some("claims.desktop".to_owned()));
        assert_eq!(
            lookup("[Default Applications]\napplication/x-seeddesk-test=missing.desktop;installed.desktop;\n"),
            Some("installed.desktop".to_owned())
        );
        assert_eq!(
            lookup("[Added Associations]\napplication/x-seeddesk-test=added.desktop;\n"),
            Some("added.desktop".to_owned())
        );
        assert_eq!(
            lookup("[Removed Associations]\napplication/x-seeddesk-test=claims.desktop;\n"),
            None
        );
        assert_eq!(
            gio_default_from("Default application for ?text/plain?: org.example.Editor.desktop\nRegistered applications:\n\tother.desktop\n"),
            Some("org.example.Editor.desktop".to_owned())
        );
        assert_eq!(
            gio_default_from("No default applications for ?text/plain?\n"),
            None
        );
    }

    #[test]
    fn a_launched_program_gets_the_file_and_the_activation_proof() {
        // Run in a disposable subprocess so native GIO does not mutate process-global session-bus
        // state.
        struct Helper(Option<Child>);
        impl Drop for Helper {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    // SAFETY: the unreaped helper leads this owned group; its
                    // PID cannot be reused until we wait below.
                    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                    let _ = child.wait();
                }
            }
        }
        let directory = bus_test_directory();
        let mut helper = Helper(Some(
            Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::session_bus_lifetime_helper",
                    "--ignored",
                    "--nocapture",
                ])
                .env(LIFETIME_HELPER_MODE, "desktop-launch")
                .env("HOME", directory.path())
                .env("PATH", "/usr/bin:/bin")
                .env(
                    SESSION_BUS_ADDRESS_ENVIRONMENT,
                    format!(
                        "unix:path={}",
                        directory.path().join("absent-bus").display()
                    ),
                )
                .env("SEEDDESK_TEST_REQUESTER_MARKER", "requester-launch")
                .env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, "stale-token")
                .env(DESKTOP_STARTUP_ID_ENVIRONMENT, "stale-startup")
                .process_group(0)
                .spawn()
                .unwrap(),
        ));
        let deadline = seeddesk_test_seal::hang_guard::deadline(LIFETIME_HELPER_TIMEOUT);
        let exit = seeddesk_wait::Process::of_child(helper.0.as_ref().unwrap()).unwrap();
        assert!(exit
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap());
        let mut child = helper.0.take().unwrap();
        // SAFETY: the ready but unreaped helper still pins this owned group.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        assert!(child.wait().unwrap().success());
    }

    fn desktop_launch_fixture() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let record = root.join("record with spaces");
        let answer = root.join("record with spaces.answer");
        seeddesk_atomic_file::write(
            &record,
            "#!/bin/sh\nprintf '%s\\0' \"$XDG_ACTIVATION_TOKEN\" \"$DESKTOP_STARTUP_ID\" \"$SEEDDESK_TEST_REQUESTER_MARKER\" \"$DBUS_SESSION_BUS_ADDRESS\" \"$GIO_LAUNCHED_DESKTOP_FILE\" \"$PWD\" \"$@\" > \"$0.answer.part\" && mv -- \"$0.answer.part\" \"$0.answer\"\n",
        )
        .unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o755)).unwrap();
        let working_directory = root.join("working directory");
        fs::create_dir(&working_directory).unwrap();
        let entry = root.join(OsString::from_vec(b"recorder with \xff.desktop".to_vec()));
        let target = root.join("exported.desktop");
        std::os::unix::fs::symlink(&target, &entry).unwrap();
        let file = root.join(OsString::from_vec(b"notes with \xfe.txt".to_vec()));
        seeddesk_atomic_file::write(&file, b"Plain words.\n").unwrap();
        let changes = seeddesk_wait::Changes::of(root).unwrap();
        for field in ["%f", "%F", "%u", "%U"] {
            for activation in [true, false] {
                seeddesk_atomic_file::write(&target, format!(
                    "[Desktop Entry]\nType=Application\nName=Recorder with spaces\nIcon=fixture-icon\nX-GIO-NoFuse=true\nStartupNotify=true\nPath={}\nExec=\"{}\" \"literal space\" %k {field} %c %i %%\n",
                    working_directory.display(), record.display()
                )).unwrap();
                assert!(launch_entry(
                    &entry,
                    &file,
                    activation.then_some("token-1"),
                    activation.then_some("startup-1")
                )
                .unwrap());
                while !answer.exists() {
                    seeddesk_wait::ready(
                        &changes,
                        seeddesk_wait::Interest::Readable,
                        &seeddesk_wait::Forever,
                    )
                    .unwrap();
                    changes.take().unwrap();
                }
                // GLib uses native filenames for file codes and file URIs for
                // URI codes, preserving spaces and non-UTF8 bytes in both.
                let document = if matches!(field, "%u" | "%U") {
                    file_uri(&file).into_bytes()
                } else {
                    file.as_os_str().as_bytes().to_vec()
                };
                let expected = [
                    if activation {
                        b"token-1".to_vec()
                    } else {
                        vec![]
                    },
                    if activation {
                        b"startup-1".to_vec()
                    } else {
                        vec![]
                    },
                    b"requester-launch".to_vec(),
                    env::var_os(SESSION_BUS_ADDRESS_ENVIRONMENT)
                        .unwrap()
                        .as_bytes()
                        .to_vec(),
                    entry.as_os_str().as_bytes().to_vec(),
                    working_directory.as_os_str().as_bytes().to_vec(),
                    b"literal space".to_vec(),
                    entry.as_os_str().as_bytes().to_vec(),
                    document,
                    b"Recorder with spaces".to_vec(),
                    b"--icon".to_vec(),
                    b"fixture-icon".to_vec(),
                    b"%".to_vec(),
                ];
                let bytes = fs::read(&answer).unwrap();
                assert_eq!(
                    bytes,
                    expected
                        .into_iter()
                        .flat_map(|mut value| {
                            value.push(0);
                            value
                        })
                        .collect::<Vec<_>>(),
                    "{field}, activation={activation}"
                );
                fs::remove_file(&answer).unwrap();
            }
        }
    }

    /// A file on this machine opens with the program its sandboxed type
    /// names, never through the system opener, which would read it again to
    /// tell its type. Only a folder or a link still goes there.
    #[test]
    fn a_local_file_never_reaches_the_system_opener() {
        let association = |mime_type: &str, local: bool, default_id: &str| ResourceAssociation {
            mime_type: mime_type.to_owned(),
            uri: "file:///home/person/item".to_owned(),
            local_path: local.then(|| PathBuf::from("/home/person/item")),
            default_id: default_id.to_owned(),
            runs_when_opened: false,
        };
        let path = Path::new("/home/person/item");
        let no_dbus = |_: &ResourceAssociation| Ok(None);
        let editor = association("text/plain", true, "editor.desktop");
        assert_eq!(
            opening(&editor, no_dbus).unwrap(),
            Opening::Entry {
                desktop_id: "editor.desktop",
                path
            }
        );
        let unknown = association(UNKNOWN_FILE_TYPE, true, "");
        let refused = opening(&unknown, no_dbus).unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("Nothing on this machine is set to open"),
            "{refused}"
        );
        let notepad = association("text/plain", true, "seeddesk-notepad.desktop");
        assert_eq!(
            opening(&notepad, no_dbus).unwrap(),
            Opening::SeedDeskApplication {
                application: "notepad",
                path
            }
        );
        let activatable = association("image/png", true, "org.example.Viewer.desktop");
        assert_eq!(
            opening(&activatable, |_: &ResourceAssociation| Ok(Some((
                "org.example.Viewer".to_owned(),
                "file:///home/person/item".to_owned()
            ))))
            .unwrap(),
            Opening::DBus {
                service: "org.example.Viewer".to_owned(),
                uri: "file:///home/person/item".to_owned()
            }
        );
        let folder = association(DIRECTORY_TYPE, true, "files.desktop");
        assert_eq!(opening(&folder, no_dbus).unwrap(), Opening::SystemOpener);
        let link = association("x-scheme-handler/https", false, "browser.desktop");
        assert_eq!(opening(&link, no_dbus).unwrap(), Opening::SystemOpener);
    }

    /// Only this person's explicit "nothing" and their choice of a SeedDesk
    /// app come before GIO's answer; every other choice is GIO's to read.
    #[test]
    fn a_files_program_is_gios_answer_after_the_persons_own() {
        use seeddesk_core::associations::Resolution;
        let choice = |user_choice: Option<&str>| Resolution {
            user_choice: user_choice.map(str::to_owned),
            ..Resolution::default()
        };
        let gio = || Ok(Some("gio.desktop".to_owned()));
        assert_eq!(
            file_default("text/plain", &choice(None), gio).unwrap(),
            "gio.desktop"
        );
        assert_eq!(
            file_default("text/plain", &choice(Some("chosen.desktop")), gio).unwrap(),
            "gio.desktop"
        );
        assert_eq!(
            file_default(
                "text/plain",
                &choice(Some("seeddesk-notepad.desktop")),
                || { panic!("GLib cannot name a SeedDesk app") }
            )
            .unwrap(),
            "seeddesk-notepad.desktop"
        );
        assert!(file_default("text/plain", &choice(Some("")), || panic!("refused first")).is_err());
        assert_eq!(
            file_default("text/plain", &choice(None), || Ok(None)).unwrap(),
            ""
        );
    }
}

/// Storage modes run before terminal compatibility; session services follow it.
#[derive(Clone, Copy)]
pub enum HelperStage {
    Early,
    AfterTerminal,
}
