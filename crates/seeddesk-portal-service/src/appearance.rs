//! The small standard desktop services SeedDesk publishes on every private
//! application bus: appearance and idle inhibition.
//!
//! Every launched program has a private Settings portal. It reports the
//! chosen theme's scheme and accent, and GNOME interface settings for GTK.
//! GTK theme names travel as settings and XSETTINGS, leaving libadwaita free
//! to install its own stylesheet and providers. Launches opt into these
//! settings without forcing GTK_THEME.
//!
//! The portal also owns its standard
//! inhibition request handles and publishes their flags without caller text;
//! a separate process activated for the historical ScreenSaver name delegates
//! its bounded cookie and lifetime protocol to [`crate::idle_inhibit`].
//!
//! It is served the way the bus itself says a service is served. Every program
//! SeedDesk launches gets a session bus of its own, and the desktop writes that
//! bus's configuration, so the configuration names a service directory of the
//! desktop's own ahead of the machine's. A program that asks for the portal
//! therefore starts *this* one, and the bus does not answer the program until
//! the name is taken. That ordering is the whole point of doing it through
//! activation: a desktop that instead raced to own the name after the launch
//! would answer some programs and not others, and the one it lost would be a
//! browser that had already asked.
//!
//! What starts is this same binary, in the mode [`PORTAL_ARGUMENT`] selects.
//! Service policy is materialized under a candidate-private root. The broker
//! turns those declarations into an accepted catalog with retained executable
//! inodes; preparing or rejecting a worker never changes active discovery.

use std::{
    collections::BTreeSet,
    fs,
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use seeddesk_core::session_control::{
    PublishedInhibitor, Publisher, ServiceKind, ServiceRecord, MAX_DBUS_CALLERS, MAX_DBUS_OPTIONS,
    MAX_DBUS_REQUESTS, MAX_DBUS_SENDER_BYTES, MAX_HANDLE_TOKEN_BYTES, MAX_REASON_BYTES,
    MAX_WINDOW_IDENTIFIER_BYTES, PORTAL_INHIBIT_FLAGS,
};

use crate::idle_inhibit;
mod generated;
pub mod gtk_theme;
mod inhibit_monitor;
pub mod theme_fonts;
use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        INTROSPECTABLE_INTERFACE, PEER_INTERFACE, PROPERTIES_INTERFACE,
    },
    portal_dbus::{self, PolicyEndpoint, PortalService},
};

/// The argument that runs this binary as the portal instead of as the desktop.
/// Only a service file this desktop wrote ever passes it.
pub const PORTAL_ARGUMENT: &str = "--seeddesk-portal";
/// Separate activation avoids simultaneous bus activations splitting well-known names.
pub const SCREENSAVER_ARGUMENT: &str = "--seeddesk-screensaver-inhibit";

/// Theme names travel via settings; setting GTK_THEME suppresses libadwaita's stylesheet and
/// accent.
pub const ENVIRONMENT: &[(&str, &str)] = &[("GTK_USE_PORTAL", "1"), ("GDK_DEBUG", "portals")];

pub const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS_INTERFACE: &str = "org.freedesktop.portal.Settings";
const INHIBIT_INTERFACE: &str = "org.freedesktop.portal.Inhibit";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
/// Version 2 adds `ReadOne`; deprecated `Read` is still answered for older clients that would
/// otherwise get nothing.
const SETTINGS_VERSION: u32 = 2;
/// Inhibition and caller-owned monitor sessions, including query responses.
const INHIBIT_VERSION: u32 = 3;

const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &str = "color-scheme";
const ACCENT_KEY: &str = "accent-color";
const CONTRAST_KEY: &str = "contrast";
const A11Y_INTERFACE_NAMESPACE: &str = "org.gnome.desktop.a11y.interface";
const HIGH_CONTRAST_KEY: &str = "high-contrast";
const INTERFACE_NAMESPACE: &str = "org.gnome.desktop.interface";
const GTK_THEME_KEY: &str = "gtk-theme";
const FONT_NAME_KEY: &str = "font-name";
const MONOSPACE_FONT_NAME_KEY: &str = "monospace-font-name";
/// Whether toolkits animate: false while the person asked for reduced
/// motion. GTK 3 and 4 read it as `gtk-enable-animations`, which libadwaita
/// follows too.
const ENABLE_ANIMATIONS_KEY: &str = "enable-animations";
/// Where GTK reads whether fontconfig's faces changed: a number that moves
/// whenever they did, which makes a running GTK program read them again.
const FONTCONFIG_NAMESPACE: &str = "org.gnome.fontconfig";
const FONTCONFIG_SERIAL_KEY: &str = "serial";
/// The settings that follow what the desktop has installed as well as the
/// preferences: an installation may finish between two preference polls.
const INSTALLED_KEYS: &[(&str, &str)] = &[
    (INTERFACE_NAMESPACE, GTK_THEME_KEY),
    (INTERFACE_NAMESPACE, FONT_NAME_KEY),
    (INTERFACE_NAMESPACE, MONOSPACE_FONT_NAME_KEY),
    (FONTCONFIG_NAMESPACE, FONTCONFIG_SERIAL_KEY),
];
const WINDOW_MANAGER_NAMESPACE: &str = "org.gnome.desktop.wm.preferences";
// Portal-selected GTK omits user GSettings fallback; omitting button-layout leaves only Close.
pub const WINDOW_BUTTON_LAYOUT: &str = ":minimize,maximize,close";
/// Prefer dark, under a dark theme, and prefer light under a light one. The
/// third reading this key has is no preference, which SeedDesk never states:
/// a desktop that answered "no preference" would have said nothing at all.
const COLOR_SCHEME_PREFER_DARK: u32 = seeddesk_ui::appearance::PREFER_DARK;
const COLOR_SCHEME_PREFER_LIGHT: u32 = seeddesk_ui::appearance::PREFER_LIGHT;

fn color_scheme(scheme: seeddesk_ui::appearance::theme::Scheme) -> u32 {
    match scheme {
        seeddesk_ui::appearance::theme::Scheme::Dark => COLOR_SCHEME_PREFER_DARK,
        seeddesk_ui::appearance::theme::Scheme::Light => COLOR_SCHEME_PREFER_LIGHT,
    }
}

/// Where the desktop keeps the service file, and the stable name the service
/// file starts. Both sit in the session runtime directory beside the bus
/// configuration that names them.
const SERVICE_DIRECTORY: &str = "services";
const PORTAL_EXECUTABLE: &str = "portal";

/// How long the bus is given to answer the portal's request for its name. The
/// bus already accepted the connection and is answering from memory, so this
/// bounds a bus that has stopped rather than a wait anything real reaches.
const NAME_GRACE: Duration = Duration::from_secs(20);
const SERVICE_SETUP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.portal_service_setup");
const MAX_OPTION_NAME_BYTES: usize = 64;

const PRIMARY_OWNER: i64 = 1;

/// Publishes the portal into `root` and returns the service directory for the bus config. Replaces
/// the symlink every generation while leaving unchanged service files untouched so a running bus
/// needs no reload.
pub fn publish(root: &Path) -> Result<PathBuf> {
    let services = root.join(SERVICE_DIRECTORY);
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&services)
        .with_context(|| format!("prepare the service directory {}", services.display()))?;

    let executable =
        crate::dbus_endpoint::stage_service_executable(root, PORTAL_EXECUTABLE, PORTAL_ARGUMENT)?;
    crate::dbus_endpoint::write_dbus_service_file(
        &services,
        PORTAL_NAME,
        &format!("{} {PORTAL_ARGUMENT}", executable.display()),
    )?;
    crate::dbus_endpoint::write_dbus_service_file(
        &services,
        idle_inhibit::SCREENSAVER_NAME,
        &format!("{} {SCREENSAVER_ARGUMENT}", executable.display()),
    )?;
    crate::file_manager::publish(root)?;
    Ok(services)
}

/// Serves the portal until the activating bus exits, taking the bus address solely from the
/// environment set by the bus that activates this mode.
pub fn serve() -> Result<()> {
    serve_name(PORTAL_NAME)
}

/// Serves the compatibility idle-inhibition name in its own activation
/// process. Its helper keeps an authenticated broker connection for the
/// lifetime of the application's ScreenSaver cookies.
pub fn serve_screensaver() -> Result<()> {
    serve_name(idle_inhibit::SCREENSAVER_NAME)
}

fn serve_name(name: &'static str) -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("the desktop service is started by a message bus, and no bus named itself")?;
    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    serve_on(&socket_of(&address)?, uid, name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PortalInhibitor {
    sender: String,
    handle: String,
    flags: u32,
}

struct PortalState {
    inhibitors: Vec<PortalInhibitor>,
    monitors: Vec<inhibit_monitor::Monitor>,
    used_monitor_paths: BTreeSet<String>,
    monitor_messages: Vec<Message>,
    command: Option<seeddesk_core::session_control::EndSessionCommand>,
    locked: Option<bool>,
    runtime: PathBuf,
    next_handle: u64,
    publisher: Publisher,
}

impl PortalState {
    fn new(publisher: Publisher) -> Self {
        Self {
            runtime: publisher.runtime_directory().to_owned(),
            inhibitors: Vec::new(),
            monitors: Vec::new(),
            used_monitor_paths: BTreeSet::new(),
            monitor_messages: Vec::new(),
            command: None,
            locked: None,
            next_handle: 1,
            publisher,
        }
    }

    fn publish(&self) -> Result<()> {
        if self.inhibitors.is_empty() && self.monitors.is_empty() {
            self.publisher.clear();
            return Ok(());
        }
        self.publisher.publish(
            &ServiceRecord::for_current_process(
                self.inhibitors
                    .iter()
                    .map(|inhibitor| PublishedInhibitor {
                        flags: inhibitor.flags,
                    })
                    .collect(),
                self.monitor_participants(),
            )?,
            ServiceKind::Portal,
        )
    }

    fn remove_sender(&mut self, sender: &str) {
        let before = self.inhibitors.len();
        let monitors_before = self.monitors.len();
        self.remove_monitor_sender(sender);
        self.inhibitors
            .retain(|inhibitor| inhibitor.sender != sender);
        if self.inhibitors.len() != before || self.monitors.len() != monitors_before {
            if let Err(error) = self.publish() {
                // Keep the prior atomic record on publish failure: retaining vanished sender claims
                // is safe, whereas clearing it would fail open for live claims.
                eprintln!("portal_inhibitor_publication_failed error={error:#}");
            }
        }
    }

    fn owns_request(&self, path: Option<&str>) -> bool {
        path.is_some_and(|path| {
            self.inhibitors
                .iter()
                .any(|inhibitor| inhibitor.handle == path)
        })
    }

    fn request_handles(&self) -> Vec<String> {
        self.inhibitors
            .iter()
            .map(|inhibitor| inhibitor.handle.clone())
            .chain(self.used_monitor_paths.iter().cloned())
            .collect()
    }
}

pub use seeddesk_core::dbus::{disappeared_sender, socket_of, subscribe_to_name_disappearance};

enum DesktopService {
    Portal(Box<PortalState>),
    Idle(idle_inhibit::Service),
}

impl DesktopService {
    fn answer(
        &mut self,
        call: &Message,
        portal: Option<&PortalService>,
        appearance: Option<&seeddesk_ui::appearance::Snapshot>,
    ) -> Result<Message> {
        match self {
            Self::Portal(state) => Ok(answer_with_appearance(call, state, portal, appearance)),
            Self::Idle(service) => Ok(service.answer(call)?.unwrap_or_else(|| {
                Message::error_to(
                    call,
                    "org.freedesktop.DBus.Error.UnknownObject",
                    "the idle-inhibition service has no such object",
                )
            })),
        }
    }

    fn caller_disappeared(&mut self, message: &Message) -> Result<()> {
        match self {
            Self::Portal(state) => {
                if let Some(sender) = disappeared_sender(message) {
                    state.remove_sender(sender);
                }
                Ok(())
            }
            Self::Idle(service) => service.caller_disappeared(message),
        }
    }

    fn owns_portal_request(&self, path: Option<&str>) -> bool {
        matches!(self, Self::Portal(state) if state.owns_request(path) || state.owns_monitor(path))
    }

    fn portal_request_handles(&self) -> Vec<String> {
        match self {
            Self::Portal(state) => state.request_handles(),
            Self::Idle(_) => Vec::new(),
        }
    }
}

fn serve_on(socket: &Path, uid: u32, name: &'static str) -> Result<()> {
    let service = match name {
        PORTAL_NAME => DesktopService::Portal(Box::new(PortalState::new(
            Publisher::from_environment(ServiceKind::Portal)
                .context("prepare the portal's application inhibitor publication")?,
        ))),
        idle_inhibit::SCREENSAVER_NAME => {
            DesktopService::Idle(idle_inhibit::Service::from_environment(name)?)
        }
        _ => bail!("unknown desktop service name {name}"),
    };
    serve_on_with_service(socket, uid, PolicyEndpoint::for_session(uid), name, service)
}

#[cfg(test)]
fn serve_on_with_publisher(
    socket: &Path,
    uid: u32,
    policy: PolicyEndpoint,
    publisher: Publisher,
) -> Result<()> {
    serve_on_with_service(
        socket,
        uid,
        policy,
        PORTAL_NAME,
        DesktopService::Portal(Box::new(PortalState::new(publisher))),
    )
}

#[cfg(test)]
fn serve_on_with_inhibitor(
    socket: &Path,
    uid: u32,
    policy: PolicyEndpoint,
    name: &'static str,
    inhibitor: idle_inhibit::Service,
) -> Result<()> {
    serve_on_with_service(socket, uid, policy, name, DesktopService::Idle(inhibitor))
}

/// `policy` is where a portal's permission questions go. A name which serves
/// no portal never asks one.
fn serve_on_with_service(
    socket: &Path,
    uid: u32,
    policy: PolicyEndpoint,
    name: &'static str,
    service: DesktopService,
) -> Result<()> {
    let appearance_store = if cfg!(test) {
        seeddesk_ui::appearance::Store::new(
            socket.parent().unwrap_or(Path::new(".")).join("appearance"),
        )
    } else {
        seeddesk_ui::appearance::Store::for_session().map_err(anyhow::Error::msg)?
    };
    serve_on_with_appearance_store(socket, uid, policy, name, service, appearance_store)
}

fn serve_on_with_appearance_store(
    socket: &Path,
    uid: u32,
    policy: PolicyEndpoint,
    name: &'static str,
    mut service: DesktopService,
    appearance_store: seeddesk_ui::appearance::Store,
) -> Result<()> {
    let session_changes = match &mut service {
        DesktopService::Portal(state) => {
            let changes = seeddesk_wait::Changes::of(
                &state
                    .runtime
                    .join(seeddesk_core::session_control::RECORD_DIRECTORY),
            )?;
            if let Some(status) =
                seeddesk_core::session_control::read_session_status(&state.runtime)?
            {
                state.set_monitor_lock(status.locked);
            }
            Some(changes)
        }
        _ => None,
    };
    let appearance_wake = (name == PORTAL_NAME)
        .then(seeddesk_wait::Wake::new)
        .transpose()
        .context("create portal appearance wake")?
        .map(Arc::new);
    let mut appearance = appearance_wake
        .as_ref()
        .map(|wake| {
            let notify_wake = Arc::clone(wake);
            seeddesk_ui::appearance::Client::notifying(
                appearance_store,
                Arc::new(move || {
                    let _ = notify_wake.wake();
                }),
            )
        })
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let mut installed_changes = (name == PORTAL_NAME)
        .then(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .and_then(|home| {
                    seeddesk_wait::Paths::new([
                        home.join(".local/share/themes"),
                        home.join(".local/share/fonts"),
                    ])
                    .ok()
                })
        })
        .flatten();
    let mut connection = Connection::open(socket, uid)
        .context("join the session bus that asked for the desktop's portal")?;
    // Queue before RequestName without awaiting the broker, which may await this activation.
    let _principal_registration = if name == PORTAL_NAME {
        seeddesk_core::desktop_service::begin_principal_relay_registration(
            policy.path(),
            crate::portal::PORTAL_TRANSPORT_TIMEOUT,
        )
        .ok()
    } else {
        None
    };
    let mut portal =
        (name == PORTAL_NAME).then(|| PortalService::new_for_bus(policy.clone(), socket, uid));
    // Separate connection for identity queries avoids blocking or consuming concurrent app calls on
    // the service connection.
    let mut identities = if portal.is_some() {
        Some(
            Connection::open(socket, uid)
                .context("join the session bus for authenticated portal sender identities")?,
        )
    } else {
        None
    };
    // Install NameOwnerChanged match before RequestName so immediate caller disconnects cannot leak
    // grants.
    let subscribed = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
            Value::Str(
                "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'"
                    .to_owned(),
            ),
        ]),
    )?;
    #[cfg(not(test))]
    let _principal_registration = if portal.is_some() {
        // Queue provenance registration before taking the bus name without waiting on the broker
        // (which may be waiting on this activation); rejection only forfeits remembered app
        // identity, keeping per-instance permissions.
        seeddesk_core::desktop_service::begin_principal_relay_registration(
            policy.path(),
            crate::portal::PORTAL_TRANSPORT_TIMEOUT,
        )
        .ok()
    } else {
        None
    };
    let requested = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
    )?;
    let mut announcements = appearance
        .as_ref()
        .map(|appearance| AppearanceAnnouncements::new(appearance.snapshot()));
    let mut owned = false;
    let mut subscription_ready = false;
    let deadline = SERVICE_SETUP.deadline(NAME_GRACE);
    loop {
        if let (DesktopService::Portal(state), Some(changes)) = (&mut service, &session_changes) {
            if crate::session_manager::session_control_changed(changes)? {
                if let Err(error) = state.sync_monitor_command() {
                    eprintln!("portal_session_command_failed error={error:#}");
                }
                match seeddesk_core::session_control::read_session_status(&state.runtime) {
                    Ok(Some(status)) => state.set_monitor_lock(status.locked),
                    Ok(None) => {}
                    Err(error) => eprintln!("portal_session_status_failed error={error:#}"),
                }
            }
        }
        if let Some(wake) = &appearance_wake {
            let _ = wake.clear();
        }
        if let Some(changes) = installed_changes.as_mut() {
            if changes.take().is_err() {
                installed_changes = None;
            }
        }
        if let (Some(appearance), Some(announcements)) =
            (appearance.as_mut(), announcements.as_mut())
        {
            let moved = appearance.poll(seeddesk_core::clock::behaviour());
            for signal in announcements.signals(appearance.snapshot(), moved, owned) {
                connection.send(signal)?;
            }
        }
        connection.flush()?;
        if !connection.wants_write() {
            if let Some(portal) = portal.as_mut() {
                portal.messages_flushed();
            }
        }
        let arrived = match connection.receive() {
            Ok(arrived) => arrived,
            // Bus closure ends this activation process, but protocol errors arrive here too, so the
            // reason is named rather than assumed in logs.
            Err(_error) if owned => {
                if let Some(portal) = portal.as_mut() {
                    portal.disconnect();
                }
                eprintln!("portal_bus_ended failure=connection_or_protocol");
                return Ok(());
            }
            Err(error) => return Err(error).context("read the session bus"),
        };
        for message in arrived {
            if message.reply_serial == Some(subscribed) {
                subscription_ready = match_installed(&message)?;
            } else if message.reply_serial == Some(requested) {
                owned = holds_the_name(&message)?;
                // Wake the appearance watcher immediately once owned: appearance changes made after
                // the bus granted the name but before this reply arrived would otherwise wait for
                // the next turn.
                if owned {
                    if let Some(wake) = &appearance_wake {
                        let _ = wake.wake();
                    }
                }
            } else if message.kind == MessageKind::MethodCall {
                if let Some(portal) = portal.as_mut() {
                    portal.replace_external_request_handles(service.portal_request_handles());
                }
                let answers = if service.owns_portal_request(message.path.as_deref()) {
                    None
                } else if let Some(portal) = portal.as_mut() {
                    // Email captures the original bus and sender before any
                    // numeric-PID dispatch; its bounded worker does all queries.
                    if let Some(answers) = portal.handle_email_from(&message, &connection, socket) {
                        for answer in answers {
                            connection.send(answer)?;
                        }
                        continue;
                    }
                    // Realtime captures the original daemon and unique sender
                    // here; all identity queries and host work run off-thread.
                    if let Some(answers) =
                        portal.handle_realtime_from(&message, &connection, socket)
                    {
                        for answer in answers {
                            connection.send(answer)?;
                        }
                        continue;
                    }
                    let caller_pid = portal_dbus::requires_caller_pid(&message)
                        .then(|| {
                            authenticated_sender_pid(
                                identities
                                    .as_mut()
                                    .expect("a portal service has an identity connection"),
                                &message,
                            )
                        })
                        .transpose()
                        .ok()
                        .flatten();
                    let caller = portal_dbus::requires_caller_process(&message)
                        .then(|| {
                            authenticated_portal_caller(
                                &connection,
                                identities.as_mut().expect("portal identity connection"),
                                &message,
                            )
                        })
                        .transpose()
                        .ok()
                        .flatten();
                    portal.handle_from_authenticated_caller(&message, caller_pid, caller)
                } else {
                    None
                };
                if let Some(answers) = answers {
                    for answer in answers {
                        connection.send(answer)?;
                    }
                } else {
                    connection.send(
                        service.answer(
                            &message,
                            portal.as_ref(),
                            appearance
                                .as_ref()
                                .map(seeddesk_ui::appearance::Client::snapshot),
                        )?,
                    )?;
                    if let DesktopService::Portal(state) = &mut service {
                        for signal in state.monitor_messages.drain(..) {
                            connection.send(signal)?;
                        }
                    }
                }
            } else if message.kind == MessageKind::Signal {
                if let Some(sender) = disappeared_sender(&message) {
                    if let Some(portal) = portal.as_mut() {
                        portal.sender_disconnected(sender);
                    }
                }
                service.caller_disappeared(&message)?;
            }
        }
        if let Some(portal) = portal.as_mut() {
            for answer in portal.poll() {
                connection.send(answer)?;
            }
        }
        if let DesktopService::Portal(state) = &mut service {
            for signal in state.monitor_messages.drain(..) {
                connection.send(signal)?;
            }
        }
        let ready = owned && subscription_ready;
        if !ready && SERVICE_SETUP.expired(deadline) {
            bail!("the session bus never completed the desktop portal's service setup");
        }
        connection.flush()?;
        if !connection.wants_write() {
            if let DesktopService::Portal(state) = &mut service {
                if let Err(error) = state.monitor_messages_flushed() {
                    eprintln!("portal_session_publication_failed error={error:#}");
                }
            }
            if let Some(portal) = portal.as_mut() {
                portal.messages_flushed();
            }
        }
        // Wait without a deadline once the name is held (bus closure wakes us); bound the wait
        // beforehand so an unresponsive bus fails rather than hanging.
        let wait = if ready {
            let mut wait = portal.as_ref().and_then(PortalService::wait_duration);
            if let Some(deadline) = appearance
                .as_ref()
                .and_then(seeddesk_ui::appearance::Client::deadline)
            {
                let remaining =
                    deadline.saturating_duration_since(seeddesk_core::clock::behaviour());
                wait = Some(wait.map_or(remaining, |current| current.min(remaining)));
            }
            if appearance.is_some()
                && installed_changes.is_none()
                && std::env::var_os("HOME").is_some()
            {
                wait = Some(
                    wait.unwrap_or(Duration::from_millis(200))
                        .min(Duration::from_millis(200)),
                );
            }
            wait
        } else {
            Some(NAME_GRACE)
        };
        let mut wakes = portal
            .as_ref()
            .map(PortalService::wake_descriptors)
            .unwrap_or_default();
        if let Some(changes) = &session_changes {
            wakes.push(changes.as_fd());
        }
        if let Some(wake) = &appearance_wake {
            wakes.push(wake.as_fd());
        }
        if let Some(changes) = &installed_changes {
            wakes.push(changes.as_fd());
        }
        connection.wait_with_wakes(wait, &wakes);
    }
}

/// Ask the bus daemon which kernel process owns the unique sender it placed
/// on a method call. Neither the application's app-id claims nor its parent
/// window string participates in capture authority.
fn authenticated_sender_pid(connection: &mut Connection, call: &Message) -> Result<u32> {
    let sender = call
        .sender
        .as_deref()
        .context("the session bus delivered a portal call without a sender")?;
    crate::dbus_endpoint::query_sender_pid(connection, sender)
}

/// Whether the bus accepted the disconnect-watch subscription that makes caller ownership
/// enforceable after a client disconnects.
fn match_installed(reply: &Message) -> Result<bool> {
    if reply.kind == MessageKind::Error {
        bail!(
            "the session bus refused the portal's disconnect watch: {}",
            reply.error_name.clone().unwrap_or_default()
        );
    }
    if reply.kind != MessageKind::MethodReturn {
        bail!("the session bus sent an invalid answer to AddMatch");
    }
    Ok(true)
}

fn holds_the_name(reply: &Message) -> Result<bool> {
    if reply.kind == MessageKind::Error {
        bail!(
            "the session bus refused the desktop's portal its name: {}",
            reply.error_name.clone().unwrap_or_default()
        );
    }
    if reply.body.first().and_then(Value::as_i64) != Some(PRIMARY_OWNER) {
        bail!("another program on this session bus is already the desktop's portal");
    }
    Ok(true)
}

fn invalid_args(call: &Message, message: &str) -> Message {
    Message::error_to(call, "org.freedesktop.DBus.Error.InvalidArgs", message)
}

fn invalid_portal_argument(call: &Message, message: &str) -> Message {
    Message::error_to(
        call,
        "org.freedesktop.portal.Error.InvalidArgument",
        message,
    )
}

fn unique_sender(call: &Message) -> Option<&str> {
    crate::dbus_endpoint::strict_unique_sender(call, MAX_DBUS_SENDER_BYTES)
}

fn valid_handle_token(token: &str) -> bool {
    crate::dbus_endpoint::valid_handle_token(token, MAX_HANDLE_TOKEN_BYTES)
}

fn portal_options(value: &Value) -> Option<&[Value]> {
    let Value::Array { element, items } = value else {
        return None;
    };
    if element != "{sv}" || items.len() > MAX_DBUS_OPTIONS {
        return None;
    }
    let mut names = BTreeSet::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            return None;
        };
        let Value::Str(name) = key.as_ref() else {
            return None;
        };
        if name.len() > MAX_OPTION_NAME_BYTES
            || !names.insert(name.as_str())
            || !matches!(value.as_ref(), Value::Variant(_))
        {
            return None;
        }
    }
    Some(items)
}

fn portal_option<'a>(options: &'a [Value], name: &str) -> Option<&'a Value> {
    options.iter().find_map(|option| match option {
        Value::DictEntry(key, value) if key.as_str() == Some(name) => match value.as_ref() {
            Value::Variant(value) => Some(value.as_ref()),
            _ => None,
        },
        _ => None,
    })
}

fn sender_handle(sender: &str, token: &str) -> String {
    let sender = crate::dbus_endpoint::sanitize_sender_dots(sender);
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

fn inhibit(call: &Message, state: &mut PortalState, portal: Option<&PortalService>) -> Message {
    let Some(sender) = unique_sender(call) else {
        return invalid_args(call, "an inhibitor requires a bounded unique D-Bus sender");
    };
    let [Value::Str(window), Value::Uint32(flags), options] = call.body.as_slice() else {
        return invalid_args(
            call,
            "Inhibit expects window, flags, and an options dictionary",
        );
    };
    let Some(options) = portal_options(options) else {
        return invalid_portal_argument(call, "Inhibit options are not a bounded a{sv} dictionary");
    };
    if window.len() > MAX_WINDOW_IDENTIFIER_BYTES
        || *flags == 0
        || *flags & !PORTAL_INHIBIT_FLAGS != 0
    {
        return invalid_portal_argument(
            call,
            "Inhibit carries an oversized window or invalid flags",
        );
    }
    if let Some(reason) = portal_option(options, "reason") {
        if !matches!(reason, Value::Str(reason) if reason.len() <= MAX_REASON_BYTES) {
            return invalid_portal_argument(call, "the inhibitor reason is not bounded text");
        }
    }
    let supplied_token = portal_option(options, "handle_token");
    if supplied_token
        .is_some_and(|token| !matches!(token, Value::Str(token) if valid_handle_token(token)))
    {
        return invalid_portal_argument(
            call,
            "the inhibitor handle token is not a valid object-path element",
        );
    }
    if state.inhibitors.len() >= MAX_DBUS_REQUESTS {
        return Message::error_to(
            call,
            "org.freedesktop.portal.Error.Failed",
            "this private bus has reached its inhibitor limit",
        );
    }
    let callers = state
        .inhibitors
        .iter()
        .map(|inhibitor| inhibitor.sender.as_str())
        .chain(state.monitor_senders())
        .collect::<BTreeSet<_>>();
    if !callers.contains(sender) && callers.len() >= MAX_DBUS_CALLERS {
        return Message::error_to(
            call,
            "org.freedesktop.portal.Error.Failed",
            "this private bus has reached its caller limit",
        );
    }
    let occupied = |path: &str, state: &PortalState| {
        state
            .inhibitors
            .iter()
            .any(|inhibitor| inhibitor.handle == path)
            || state.used_monitor_paths.contains(path)
            || portal.is_some_and(|portal| portal.handle_path_was_used(path))
    };
    let handle = if let Some(token) = supplied_token.and_then(Value::as_str) {
        sender_handle(sender, token)
    } else {
        let mut available = None;
        // Generated tokens are a convenience for older callers. Search only a
        // bounded run and never hand back a path another portal interface has
        // already used.
        for _ in 0..=MAX_DBUS_REQUESTS {
            let token = format!("seeddesk_{}", state.next_handle);
            state.next_handle = state.next_handle.saturating_add(1);
            let candidate = sender_handle(sender, &token);
            if !occupied(&candidate, state) {
                available = Some(candidate);
                break;
            }
        }
        let Some(available) = available else {
            return Message::error_to(
                call,
                "org.freedesktop.portal.Error.Failed",
                "no bounded portal request handle is available",
            );
        };
        available
    };
    if occupied(&handle, state) {
        return Message::error_to(
            call,
            "org.freedesktop.portal.Error.Exists",
            "that portal request handle already exists or was used",
        );
    }
    state.inhibitors.push(PortalInhibitor {
        sender: sender.to_owned(),
        handle: handle.clone(),
        flags: *flags,
    });
    if let Err(error) = state.publish() {
        state.inhibitors.pop();
        return Message::error_to(
            call,
            "org.freedesktop.portal.Error.Failed",
            &format!("the inhibitor could not be published: {error:#}"),
        );
    }
    Message::reply_to(call, vec![Value::ObjectPath(handle)])
}

fn close_inhibitor(call: &Message, state: &mut PortalState) -> Message {
    if !call.body.is_empty() {
        return invalid_args(call, "Request.Close takes no arguments");
    }
    let Some(sender) = unique_sender(call) else {
        return invalid_args(call, "Request.Close requires a unique D-Bus sender");
    };
    let path = call.path.as_deref().unwrap_or_default();
    let Some(index) = state
        .inhibitors
        .iter()
        .position(|inhibitor| inhibitor.handle == path)
    else {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "this request handle is no longer active",
        );
    };
    if state.inhibitors[index].sender != sender {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "only the caller that created an inhibitor may close it",
        );
    }
    state.inhibitors.remove(index);
    if let Err(error) = state.publish() {
        // Retain the prior atomic record on publish failure: keeping the just-released blocker is
        // safe for the explicit override, whereas clearing it would drop live blockers.
        eprintln!("portal_inhibitor_publication_failed error={error:#}");
    }
    Message::reply_to(call, Vec::new())
}

#[cfg(test)]
fn answer(call: &Message, state: &mut PortalState, portal: Option<&PortalService>) -> Message {
    answer_with_appearance(call, state, portal, None)
}

fn answer_with_appearance(
    call: &Message,
    state: &mut PortalState,
    portal: Option<&PortalService>,
    appearance: Option<&seeddesk_ui::appearance::Snapshot>,
) -> Message {
    let answer = answer_with_history(call, state, portal, appearance);
    portal
        .and_then(|portal| portal.handle_history_error(call))
        .unwrap_or(answer)
}

fn answer_with_history(
    call: &Message,
    state: &mut PortalState,
    portal: Option<&PortalService>,
    appearance: Option<&seeddesk_ui::appearance::Snapshot>,
) -> Message {
    if state.owns_monitor(call.path.as_deref()) {
        return if call.is(inhibit_monitor::SESSION_INTERFACE, "Close") {
            inhibit_monitor::close(call, state)
        } else if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            Message::reply_to(
                call,
                vec![Value::Str(inhibit_monitor::SESSION_INTROSPECTION.into())],
            )
        } else if call.is(PEER_INTERFACE, "Ping") {
            Message::reply_to(call, Vec::new())
        } else if call.is(PROPERTIES_INTERFACE, "Get")
            && call.body
                == vec![
                    Value::Str(inhibit_monitor::SESSION_INTERFACE.into()),
                    Value::Str("version".into()),
                ]
        {
            Message::reply_to(call, vec![Value::Variant(Box::new(Value::Uint32(1)))])
        } else if call.is(PROPERTIES_INTERFACE, "GetAll")
            && call.body == vec![Value::Str(inhibit_monitor::SESSION_INTERFACE.into())]
        {
            Message::reply_to(
                call,
                vec![crate::dbus_endpoint::dictionary([(
                    "version",
                    Value::Uint32(1),
                )])],
            )
        } else {
            Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "the session monitor has no such method",
            )
        };
    }
    if call.is(REQUEST_INTERFACE, "Close") {
        return close_inhibitor(call, state);
    }
    if call.is(INTROSPECTABLE_INTERFACE, "Introspect")
        && call.path.as_deref().is_some_and(|path| {
            state
                .inhibitors
                .iter()
                .any(|inhibitor| inhibitor.handle == path)
        })
    {
        return Message::reply_to(call, vec![Value::Str(REQUEST_INTROSPECTION.to_owned())]);
    }
    let request_exists = call.path.as_deref().is_some_and(|path| {
        state
            .inhibitors
            .iter()
            .any(|inhibitor| inhibitor.handle == path)
    });
    if request_exists {
        return if call.is(PEER_INTERFACE, "Ping") {
            Message::reply_to(call, Vec::new())
        } else {
            Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "the portal request does not implement that method",
            )
        };
    }
    if call.path.as_deref() != Some(PORTAL_PATH) {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "the desktop's portal stands at one object",
        );
    }
    if call.is(INHIBIT_INTERFACE, "Inhibit") {
        inhibit(call, state, portal)
    } else if call.is(INHIBIT_INTERFACE, "CreateMonitor") {
        inhibit_monitor::create(call, state, portal)
    } else if call.is(INHIBIT_INTERFACE, "QueryEndResponse") {
        inhibit_monitor::query_response(call, state)
    } else if call.is(SETTINGS_INTERFACE, "ReadOne") || call.is(SETTINGS_INTERFACE, "Read") {
        let namespace = call
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default();
        let key = call.body.get(1).and_then(Value::as_str).unwrap_or_default();
        let Some(value) = setting_for(appearance, namespace, key) else {
            return Message::error_to(
                call,
                "org.freedesktop.portal.Error.NotFound",
                "this desktop states no such setting",
            );
        };
        // Deprecated Settings.Read protocol wraps the returned value in an extra Variant.
        let value = if call.member.as_deref() == Some("Read") {
            Value::Variant(Box::new(value))
        } else {
            value
        };
        Message::reply_to(call, vec![Value::Variant(Box::new(value))])
    } else if call.is(SETTINGS_INTERFACE, "ReadAll") {
        let asked = call.body.first().and_then(Value::as_array).unwrap_or(&[]);
        let mut namespaces = Vec::new();
        for namespace in [
            APPEARANCE_NAMESPACE,
            A11Y_INTERFACE_NAMESPACE,
            INTERFACE_NAMESPACE,
            WINDOW_MANAGER_NAMESPACE,
            FONTCONFIG_NAMESPACE,
        ] {
            if wanted(asked, namespace) {
                namespaces.push(Value::DictEntry(
                    Box::new(Value::Str(namespace.to_owned())),
                    Box::new(crate::dbus_endpoint::dictionary(
                        APPEARANCE_KEYS
                            .iter()
                            .filter(|(space, _)| *space == namespace)
                            .filter_map(|(_, key)| {
                                Some((*key, setting_for(appearance, namespace, key)?))
                            }),
                    )),
                ));
            }
        }
        Message::reply_to(
            call,
            vec![Value::Array {
                element: "{sa{sv}}".to_owned(),
                items: namespaces,
            }],
        )
    } else if call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll") {
        // Stateful FileChooser and capture properties are answered before this settings/inhibit
        // fallback; anything neither side owns must remain absent rather than masquerading as a
        // partial portal.
        let interface = call.body.first().and_then(Value::as_str);
        if !matches!(interface, Some(SETTINGS_INTERFACE | INHIBIT_INTERFACE)) {
            return Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownInterface",
                "the desktop's portal does not carry that interface",
            );
        }
        if call.member.as_deref() == Some("GetAll") {
            return Message::reply_to(
                call,
                vec![crate::dbus_endpoint::dictionary(
                    PROPERTIES
                        .iter()
                        .filter_map(|name| Some((*name, property(interface?, name)?))),
                )],
            );
        }
        let name = call.body.get(1).and_then(Value::as_str).unwrap_or_default();
        match property(interface.unwrap_or_default(), name) {
            Some(value) => Message::reply_to(call, vec![Value::Variant(Box::new(value))]),
            None => Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownProperty",
                "the desktop's portal has no such property",
            ),
        }
    } else if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
        Message::reply_to(call, vec![Value::Str(public_introspection())])
    } else if call.is(PEER_INTERFACE, "Ping") {
        Message::reply_to(call, Vec::new())
    } else {
        // Interfaces SeedDesk does not carry, including PickColor, are
        // absent rather than being advertised as partial implementations.
        Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "the desktop's portal does not implement this method",
        )
    }
}

/// Tracks announced appearance state so changes arriving between the bus granting our name and us
/// reading that grant are queued and emitted rather than silently becoming the baseline.
struct AppearanceAnnouncements {
    announced: seeddesk_ui::appearance::Snapshot,
    moved: bool,
    installed: Vec<Option<Value>>,
}

impl AppearanceAnnouncements {
    fn new(snapshot: &seeddesk_ui::appearance::Snapshot) -> Self {
        Self {
            announced: snapshot.clone(),
            moved: false,
            installed: INSTALLED_KEYS
                .iter()
                .map(|(namespace, key)| setting_from(snapshot, namespace, key))
                .collect(),
        }
    }

    /// The `SettingChanged` signals owed for `snapshot`, where `moved` says
    /// the preferences changed since the last turn. Until the portal holds
    /// its name nothing is sent and nothing is forgotten.
    fn signals(
        &mut self,
        snapshot: &seeddesk_ui::appearance::Snapshot,
        moved: bool,
        owned: bool,
    ) -> Vec<Message> {
        self.moved |= moved;
        if !owned {
            return Vec::new();
        }
        let changed = |namespace: &str, key: &str, value: Value| {
            Message::signal(PORTAL_PATH, SETTINGS_INTERFACE, "SettingChanged").with_body(vec![
                Value::Str(namespace.into()),
                Value::Str(key.into()),
                Value::Variant(Box::new(value)),
            ])
        };
        let mut signals = Vec::new();
        if std::mem::take(&mut self.moved) {
            for (namespace, key) in APPEARANCE_KEYS
                .iter()
                .filter(|entry| !INSTALLED_KEYS.contains(entry))
            {
                let next = setting_from(snapshot, namespace, key);
                if setting_from(&self.announced, namespace, key) != next {
                    if let Some(value) = next {
                        signals.push(changed(namespace, key, value));
                    }
                }
            }
            self.announced = snapshot.clone();
        }
        // The writers may finish between preference polls. Publish the new
        // installed names even when the preferences themselves did not move.
        for ((namespace, key), last) in INSTALLED_KEYS.iter().zip(&mut self.installed) {
            let next = setting_from(snapshot, namespace, key);
            if *last != next {
                if let Some(value) = next.clone() {
                    signals.push(changed(namespace, key, value));
                }
                *last = next;
            }
        }
        signals
    }
}

/// The value of one setting from this portal's own appearance snapshot (falling
/// back to the process snapshot only when no appearance client exists), or
/// nothing for a setting this desktop does not state.
fn setting_for(
    snapshot: Option<&seeddesk_ui::appearance::Snapshot>,
    namespace: &str,
    key: &str,
) -> Option<Value> {
    match snapshot {
        Some(snapshot) => setting_from(snapshot, namespace, key),
        None => setting_from(&seeddesk_ui::appearance::current(), namespace, key),
    }
}

const APPEARANCE_KEYS: &[(&str, &str)] = &[
    (APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY),
    (APPEARANCE_NAMESPACE, ACCENT_KEY),
    (APPEARANCE_NAMESPACE, CONTRAST_KEY),
    (A11Y_INTERFACE_NAMESPACE, HIGH_CONTRAST_KEY),
    (INTERFACE_NAMESPACE, GTK_THEME_KEY),
    (INTERFACE_NAMESPACE, FONT_NAME_KEY),
    (INTERFACE_NAMESPACE, MONOSPACE_FONT_NAME_KEY),
    (INTERFACE_NAMESPACE, "text-scaling-factor"),
    (WINDOW_MANAGER_NAMESPACE, "button-layout"),
    (FONTCONFIG_NAMESPACE, FONTCONFIG_SERIAL_KEY),
    (INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY),
];

fn setting_from(
    snapshot: &seeddesk_ui::appearance::Snapshot,
    namespace: &str,
    key: &str,
) -> Option<Value> {
    let preferences = &snapshot.preferences;
    let theme =
        || seeddesk_ui::appearance::theme::Theme::chosen(preferences, snapshot.theme.as_deref());
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let fonts = || theme_fonts::installed_for(&theme(), home().as_deref());
    match (namespace, key) {
        (APPEARANCE_NAMESPACE, CONTRAST_KEY) => {
            Some(Value::Uint32(u32::from(preferences.high_contrast)))
        }
        (A11Y_INTERFACE_NAMESPACE, HIGH_CONTRAST_KEY) => {
            Some(Value::Bool(preferences.high_contrast))
        }
        (INTERFACE_NAMESPACE, GTK_THEME_KEY) => {
            Some(Value::Str(gtk_theme::name_for(&theme(), home().as_deref())))
        }
        (WINDOW_MANAGER_NAMESPACE, "button-layout") => {
            Some(Value::Str(WINDOW_BUTTON_LAYOUT.into()))
        }
        (APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY) => {
            Some(Value::Uint32(color_scheme(snapshot.scheme())))
        }
        (APPEARANCE_NAMESPACE, ACCENT_KEY) => {
            let (r, g, b) = snapshot.portal_accent();
            Some(Value::Struct(vec![
                Value::Double(r),
                Value::Double(g),
                Value::Double(b),
            ]))
        }
        (INTERFACE_NAMESPACE, FONT_NAME_KEY) => Some(Value::Str(format!(
            "{} 10",
            theme_fonts::interface_font_name(snapshot, fonts().is_some())
        ))),
        (INTERFACE_NAMESPACE, MONOSPACE_FONT_NAME_KEY) => Some(Value::Str(format!(
            "{} 11",
            theme_fonts::monospace_font_name(snapshot, fonts().is_some())
        ))),
        (FONTCONFIG_NAMESPACE, FONTCONFIG_SERIAL_KEY) => {
            Some(Value::Int32(theme_fonts::serial(fonts().as_deref())))
        }
        (INTERFACE_NAMESPACE, "text-scaling-factor") => Some(Value::Double(
            f64::from(preferences.text_size.percent()) / 100.0,
        )),
        (INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY) => {
            Some(Value::Bool(!preferences.reduced_motion))
        }
        _ => None,
    }
}

/// Matches `ReadAll` namespace filters: empty matches everything, a name matches itself, and
/// trailing `*` matches everything under that prefix.
fn wanted(asked: &[Value], namespace: &str) -> bool {
    asked.is_empty()
        || asked.iter().filter_map(Value::as_str).any(|pattern| {
            pattern.is_empty()
                || pattern
                    .strip_suffix('*')
                    .map_or(pattern == namespace, |prefix| namespace.starts_with(prefix))
        })
}

const PROPERTIES: &[&str] = &["version"];

fn property(interface: &str, name: &str) -> Option<Value> {
    match (interface, name) {
        (SETTINGS_INTERFACE, "version") => Some(Value::Uint32(SETTINGS_VERSION)),
        (INHIBIT_INTERFACE, "version") => Some(Value::Uint32(INHIBIT_VERSION)),
        _ => None,
    }
}

pub fn public_introspection() -> String {
    let (before, after) = INTROSPECTION
        .rsplit_once("</node>")
        .expect("portal introspection node");
    format!(
        "{before}{}\n{}{}{}{}{}{}{}\n</node>{after}",
        crate::portal_realtime::INTROSPECTION,
        portal_dbus::camera_introspection(),
        portal_dbus::background_introspection(),
        portal_dbus::dynamic_launcher::INTROSPECTION,
        portal_dbus::OPEN_URI_INTROSPECTION,
        portal_dbus::email_compose::INTROSPECTION,
        portal_dbus::TRASH_INTROSPECTION,
        portal_dbus::notification::INTROSPECTION,
    )
}

/// The base interfaces, extended by the separately owned public portals.
pub const INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.portal.Settings\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <signal name=\"SettingChanged\">\n\
\x20     <arg type=\"s\" name=\"namespace\"/>\n\
\x20     <arg type=\"s\" name=\"key\"/>\n\
\x20     <arg type=\"v\" name=\"value\"/>\n\
\x20   </signal>\n\
\x20   <method name=\"ReadAll\">\n\
\x20     <arg type=\"as\" name=\"namespaces\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sa{sv}}\" name=\"value\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"Read\">\n\
\x20     <arg type=\"s\" name=\"namespace\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"key\" direction=\"in\"/>\n\
\x20     <arg type=\"v\" name=\"value\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"ReadOne\">\n\
\x20     <arg type=\"s\" name=\"namespace\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"key\" direction=\"in\"/>\n\
\x20     <arg type=\"v\" name=\"value\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
 <interface name=\"org.freedesktop.portal.Wallpaper\">\n\
   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
   <method name=\"SetWallpaperFile\">\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"h\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"o\" direction=\"out\"/>\n\
   </method>\n\
   <method name=\"SetWallpaperURI\">\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"o\" direction=\"out\"/>\n\
   </method>\n\
 </interface>\n\
 <interface name=\"org.freedesktop.portal.Print\">\n\
   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
   <method name=\"PreparePrint\">\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"o\" direction=\"out\"/>\n\
   </method>\n\
   <method name=\"Print\">\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"s\" direction=\"in\"/>\n\
     <arg type=\"h\" direction=\"in\"/>\n\
     <arg type=\"a{sv}\" direction=\"in\"/>\n\
     <arg type=\"o\" direction=\"out\"/>\n\
   </method>\n\
 </interface>\n\
\x20 <interface name=\"org.freedesktop.portal.FileChooser\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"OpenFile\">\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"title\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"SaveFile\">\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"title\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"SaveFiles\">\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"title\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.portal.ScreenCast\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <property name=\"AvailableSourceTypes\" type=\"u\" access=\"read\"/>\n\
\x20   <property name=\"AvailableCursorModes\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"CreateSession\">\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"SelectSources\">\n\
\x20     <arg type=\"o\" name=\"session_handle\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"Start\">\n\
\x20     <arg type=\"o\" name=\"session_handle\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"OpenPipeWireRemote\">\n\
\x20     <arg type=\"o\" name=\"session_handle\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"h\" name=\"pipewire_fd\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.portal.RemoteDesktop\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <property name=\"AvailableDeviceTypes\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"CreateSession\">\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"SelectDevices\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"Start\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"ConnectToEIS\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"h\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyPointerMotion\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyPointerMotionAbsolute\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyPointerButton\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"i\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyPointerAxis\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyPointerAxisDiscrete\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"i\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyKeyboardKeycode\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"i\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyKeyboardKeysym\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"i\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyTouchDown\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyTouchMotion\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20     <arg type=\"d\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20   <method name=\"NotifyTouchUp\">\n\
\x20     <arg type=\"o\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" direction=\"in\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.portal.Screenshot\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"Screenshot\">\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"PickColor\">\n\
\x20     <arg type=\"s\" name=\"parent_window\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
 <interface name=\"org.freedesktop.portal.GlobalShortcuts\">\n\
  <property name=\"version\" type=\"u\" access=\"read\"/>\n\
  <method name=\"CreateSession\"><arg name=\"options\" type=\"a{sv}\" direction=\"in\"/><arg name=\"handle\" type=\"o\" direction=\"out\"/></method>\n\
  <method name=\"BindShortcuts\"><arg name=\"session_handle\" type=\"o\" direction=\"in\"/><arg name=\"shortcuts\" type=\"a(sa{sv})\" direction=\"in\"/><arg name=\"parent_window\" type=\"s\" direction=\"in\"/><arg name=\"options\" type=\"a{sv}\" direction=\"in\"/><arg name=\"request_handle\" type=\"o\" direction=\"out\"/></method>\n\
  <method name=\"ListShortcuts\"><arg name=\"session_handle\" type=\"o\" direction=\"in\"/><arg name=\"options\" type=\"a{sv}\" direction=\"in\"/><arg name=\"request_handle\" type=\"o\" direction=\"out\"/></method>\n\
  <method name=\"ConfigureShortcuts\"><arg name=\"session_handle\" type=\"o\" direction=\"in\"/><arg name=\"parent_window\" type=\"s\" direction=\"in\"/><arg name=\"options\" type=\"a{sv}\" direction=\"in\"/></method>\n\
  <signal name=\"Activated\"><arg name=\"session_handle\" type=\"o\"/><arg name=\"shortcut_id\" type=\"s\"/><arg name=\"timestamp\" type=\"t\"/><arg name=\"options\" type=\"a{sv}\"/></signal>\n\
  <signal name=\"Deactivated\"><arg name=\"session_handle\" type=\"o\"/><arg name=\"shortcut_id\" type=\"s\"/><arg name=\"timestamp\" type=\"t\"/><arg name=\"options\" type=\"a{sv}\"/></signal>\n\
  <signal name=\"ShortcutsChanged\"><arg name=\"session_handle\" type=\"o\"/><arg name=\"shortcuts\" type=\"a(sa{sv})\"/></signal>\n\
 </interface>\n\
\x20 <interface name=\"org.freedesktop.portal.Inhibit\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"Inhibit\">\n\
\x20     <arg type=\"s\" name=\"window\" direction=\"in\"/>\n\
\x20     <arg type=\"u\" name=\"flags\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"options\" direction=\"in\"/>\n\
\x20     <arg type=\"o\" name=\"handle\" direction=\"out\"/>\n\
\x20   </method>\n\
  <method name=\"CreateMonitor\"><arg name=\"window\" type=\"s\" direction=\"in\"/><arg name=\"options\" type=\"a{sv}\" direction=\"in\"/><arg name=\"handle\" type=\"o\" direction=\"out\"/></method>\n\
  <method name=\"QueryEndResponse\"><arg name=\"session_handle\" type=\"o\" direction=\"in\"/></method>\n\
  <signal name=\"StateChanged\"><arg name=\"session_handle\" type=\"o\"/><arg name=\"state\" type=\"a{sv}\"/></signal>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Properties\">\n\
\x20   <method name=\"Get\">\n\
\x20     <arg type=\"s\" name=\"interface_name\" direction=\"in\"/>\n\
\x20     <arg type=\"s\" name=\"property_name\" direction=\"in\"/>\n\
\x20     <arg type=\"v\" name=\"value\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20   <method name=\"GetAll\">\n\
\x20     <arg type=\"s\" name=\"interface_name\" direction=\"in\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"properties\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\">\n\
\x20   <method name=\"Introspect\">\n\
\x20     <arg type=\"s\" name=\"xml\" direction=\"out\"/>\n\
\x20   </method>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\">\n\
\x20   <method name=\"Ping\"/>\n\
\x20 </interface>\n\
</node>\n";

const REQUEST_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.portal.Request\">\n\
\x20   <method name=\"Close\"/>\n\
\x20 </interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface>\n\
\x20 <interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/></interface>\n\
</node>\n";

/// Fence the transport peer and sender births independently. A process that
/// imitates D-Bus cannot authorize another process by inventing its PID.
fn authenticated_portal_caller(
    service: &Connection,
    connection: &mut Connection,
    call: &Message,
) -> Result<seeddesk_core::service_principal::DelegatedProcessIdentity> {
    let service_peer = crate::service_identity::AuthenticatedBusPeer::authenticate(service)?;
    let identity_peer = crate::service_identity::AuthenticatedBusPeer::authenticate(connection)?;
    if !service_peer.same_process(&identity_peer) {
        bail!("the portal connections address different session buses")
    }
    let pid = authenticated_sender_pid(connection, call)?;
    let start_ticks = seeddesk_core::login_session::process_start_ticks(pid)
        .filter(|v| *v != 0)
        .context("the portal caller is gone")?;
    if authenticated_sender_pid(connection, call)? != pid
        || seeddesk_core::login_session::process_start_ticks(pid) != Some(start_ticks)
    {
        bail!("the portal caller changed during authentication")
    }
    service_peer.revalidate(service)?;
    identity_peer.revalidate(connection)?;
    Ok(seeddesk_core::service_principal::DelegatedProcessIdentity { pid, start_ticks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal_dbus::contract_test_support::{
        assert_introspection, assert_properties_contract, assert_single_error,
        disappeared_sender_signal, name_owner_changed, PropertiesContract,
    };
    use crate::test_dbus::{self, TestDbusDaemon};
    use std::thread;

    struct AppearanceBuses {
        benches: Vec<TestDbusDaemon>,
        services: Vec<thread::JoinHandle<Result<()>>>,
    }
    impl AppearanceBuses {
        fn new() -> Self {
            Self {
                benches: Vec::new(),
                services: Vec::new(),
            }
        }

        #[track_caller]
        fn spawn_with_store(&mut self, store: seeddesk_ui::appearance::Store) -> Connection {
            let bus = TestDbusDaemon::start();
            let publisher = Publisher::at(bus.directory(), ServiceKind::Portal, None).unwrap();
            let served = bus.socket();
            self.services.push(thread::spawn(move || {
                serve_on_with_appearance_store(
                    &served,
                    test_dbus::current_uid(),
                    portal_dbus::test_service::endpoint(),
                    PORTAL_NAME,
                    DesktopService::Portal(Box::new(PortalState::new(publisher))),
                    store,
                )
            }));
            let mut program = bus.open();
            wait_for_portal(&mut program);
            self.benches.push(bus);
            program
        }
    }
    impl Drop for AppearanceBuses {
        fn drop(&mut self) {
            self.benches.clear();
            for service in self.services.drain(..) {
                let _ = service.join();
            }
        }
    }

    #[track_caller]
    fn start_portal() -> (TestDbusDaemon, PathBuf, thread::JoinHandle<Result<()>>) {
        let bus = TestDbusDaemon::start();
        let runtime = bus.directory().to_path_buf();
        let publisher = Publisher::at(&runtime, ServiceKind::Portal, None).unwrap();
        let served = bus.socket();
        let portal = thread::spawn(move || {
            serve_on_with_publisher(
                &served,
                test_dbus::current_uid(),
                portal_dbus::test_service::endpoint(),
                publisher,
            )
        });
        (bus, runtime, portal)
    }

    #[track_caller]
    fn ask(connection: &mut Connection, member: &str, body: Vec<Value>) -> Message {
        test_dbus::ask(
            connection,
            PORTAL_NAME,
            PORTAL_PATH,
            SETTINGS_INTERFACE,
            member,
            body,
        )
    }

    #[track_caller]
    fn ask_interface(
        connection: &mut Connection,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Message {
        test_dbus::ask(connection, PORTAL_NAME, path, interface, member, body)
    }

    fn portal_options(token: &str, reason: &str) -> Value {
        crate::dbus_endpoint::dictionary([
            ("handle_token", Value::Str(token.to_owned())),
            ("reason", Value::Str(reason.to_owned())),
        ])
    }

    #[track_caller]
    fn ask_inhibit(connection: &mut Connection, token: &str, reason: &str, flags: u32) -> Message {
        ask_interface(
            connection,
            PORTAL_PATH,
            INHIBIT_INTERFACE,
            "Inhibit",
            vec![
                Value::Str(String::new()),
                Value::Uint32(flags),
                portal_options(token, reason),
            ],
        )
    }

    #[track_caller]
    fn wait_for_portal(program: &mut Connection) {
        test_dbus::wait_for_name_owner(program, PORTAL_NAME, Duration::from_secs(20));
    }

    #[track_caller]
    fn wait_for_setting_changes(
        program: &mut Connection,
        saved: &seeddesk_ui::appearance::Snapshot,
        expected_count: usize,
        forbid_color_scheme: bool,
    ) -> BTreeSet<(String, String)> {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
        let mut received = BTreeSet::new();
        while received.len() < expected_count {
            for message in program.receive().unwrap() {
                if message.is(SETTINGS_INTERFACE, "SettingChanged") {
                    let ns = message.body[0].as_str().unwrap();
                    let key = message.body[1].as_str().unwrap();
                    if forbid_color_scheme {
                        assert_ne!(key, COLOR_SCHEME_KEY);
                    }
                    assert_eq!(
                        message.body[2],
                        Value::Variant(Box::new(setting_from(saved, ns, key).unwrap()))
                    );
                    received.insert((ns.to_owned(), key.to_owned()));
                }
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "missing signals: {received:?}"
            );
            program.wait(Some(Duration::from_millis(20)));
        }
        received
    }

    #[test]
    fn appearance_unit_settings_disconnect_and_publication_contracts() {
        use seeddesk_ui::appearance::{Accent, Preferences, Snapshot};

        assert_eq!(
            disappeared_sender(&disappeared_sender_signal(":1.42")),
            Some(":1.42")
        );
        assert_eq!(
            disappeared_sender(&name_owner_changed(BUS_SERVICE, ":1.42", "", ":1.42")),
            None
        );
        assert_eq!(
            disappeared_sender(&name_owner_changed(
                BUS_SERVICE,
                "org.example.Program",
                ":1.42",
                ""
            )),
            None
        );
        assert_eq!(
            disappeared_sender(&name_owner_changed(":1.7", ":1.42", ":1.42", "")),
            None
        );

        let mut portal = PortalService::new(portal_dbus::test_service::endpoint());
        let request = sender_handle(":1.42", "shared");
        portal.remember_handle_for_test(&request);
        assert!(portal.handle_path_was_used(&request));
        let dir = tempfile::tempdir().unwrap();
        let publisher = Publisher::at(dir.path(), ServiceKind::Portal, None).unwrap();
        let mut state = PortalState::new(publisher);
        let mut inhibit = Message::call(PORTAL_NAME, PORTAL_PATH, INHIBIT_INTERFACE, "Inhibit")
            .with_body(vec![
                Value::Str(String::new()),
                Value::Uint32(1),
                portal_options("shared", "synthetic reason"),
            ]);
        inhibit.sender = Some(":1.42".to_owned());
        assert_single_error(
            &answer(&inhibit, &mut state, Some(&portal)),
            "org.freedesktop.portal.Error.Exists",
        );
        assert!(state.inhibitors.is_empty());

        for (addr, expected) in [
            (
                "unix:path=/run/user/1000/seeddesk/bus/dbus-Ab1,guid=cafe",
                Some("/run/user/1000/seeddesk/bus/dbus-Ab1"),
            ),
            (
                "unix:path=/run/a,guid=1;unix:path=/tmp/b,guid=2",
                Some("/run/a"),
            ),
            (
                "unix:abstract=/hidden;unix:path=/run/seeddesk%20bus",
                Some("/run/seeddesk bus"),
            ),
            ("unix:abstract=/hidden,guid=3", None),
            ("unix:path=/run/%zz", None),
        ] {
            assert_eq!(socket_of(addr).ok(), expected.map(PathBuf::from), "{addr}");
        }

        let root = tempfile::tempdir().unwrap();
        let services = publish(root.path()).unwrap();
        let service = services.join(format!("{PORTAL_NAME}.service"));
        let executable = root.path().join(PORTAL_EXECUTABLE);
        assert_eq!(
            fs::read_to_string(&service).unwrap(),
            format!(
                "[D-BUS Service]\nName={PORTAL_NAME}\nExec={} {PORTAL_ARGUMENT}\n",
                executable.display()
            )
        );
        assert_eq!(
            fs::read_to_string(
                services.join(format!("{}.service", idle_inhibit::SCREENSAVER_NAME))
            )
            .unwrap(),
            format!(
                "[D-BUS Service]\nName={}\nExec={} {SCREENSAVER_ARGUMENT}\n",
                idle_inhibit::SCREENSAVER_NAME,
                executable.display()
            )
        );
        assert_eq!(
            fs::read_link(&executable).unwrap(),
            PathBuf::from(format!("/proc/{}/exe", std::process::id()))
        );
        let written = fs::metadata(&service).and_then(|m| m.modified()).unwrap();
        assert_eq!(publish(root.path()).unwrap(), services);
        assert_eq!(
            fs::metadata(&service).and_then(|m| m.modified()).unwrap(),
            written
        );
        assert!(!root
            .path()
            .join(format!("{PORTAL_EXECUTABLE}.staged"))
            .exists());

        let still = Snapshot {
            preferences: Preferences {
                reduced_motion: true,
                ..Preferences::default()
            },
            ..Snapshot::default()
        };
        assert_eq!(
            setting_from(
                &Snapshot::default(),
                INTERFACE_NAMESPACE,
                ENABLE_ANIMATIONS_KEY
            ),
            Some(Value::Bool(true))
        );
        assert_eq!(
            setting_from(&still, INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY),
            Some(Value::Bool(false))
        );
        assert!(
            APPEARANCE_KEYS.contains(&(INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY))
                && !INSTALLED_KEYS.contains(&(INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY))
        );

        for enabled in [false, true, false] {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.high_contrast = enabled;
            for (ns, key, expected) in [
                (
                    APPEARANCE_NAMESPACE,
                    CONTRAST_KEY,
                    Value::Uint32(u32::from(enabled)),
                ),
                (
                    A11Y_INTERFACE_NAMESPACE,
                    HIGH_CONTRAST_KEY,
                    Value::Bool(enabled),
                ),
            ] {
                let read = Message::call(PORTAL_NAME, PORTAL_PATH, SETTINGS_INTERFACE, "ReadOne")
                    .with_body(vec![Value::Str(ns.into()), Value::Str(key.into())]);
                assert_eq!(
                    answer_with_appearance(&read, &mut state, None, Some(&snapshot)).body,
                    vec![Value::Variant(Box::new(expected.clone()))]
                );
                let all = Message::call(PORTAL_NAME, PORTAL_PATH, SETTINGS_INTERFACE, "ReadAll")
                    .with_body(vec![Value::strings([ns.into()])]);
                assert_eq!(
                    answer_with_appearance(&all, &mut state, None, Some(&snapshot)).body[0]
                        .entry(ns)
                        .and_then(|v| v.entry(key)),
                    Some(&expected)
                );
                assert!(
                    APPEARANCE_KEYS.contains(&(ns, key)) && !INSTALLED_KEYS.contains(&(ns, key))
                );
                assert!(wanted(&[], ns) && wanted(&[Value::Str(ns.into())], ns));
            }
        }

        let before = Snapshot::default();
        let after = Snapshot {
            preferences: Preferences {
                accent: Accent::from_rgb([184, 157, 246]),
                ..Preferences::default()
            },
            ..Snapshot::default()
        };
        let mut announcements = AppearanceAnnouncements::new(&before);
        assert!(announcements.signals(&after, true, false).is_empty());
        let announced: Vec<_> = announcements
            .signals(&after, false, true)
            .into_iter()
            .map(|s| {
                assert!(s.is(SETTINGS_INTERFACE, "SettingChanged"));
                (
                    s.body[0].as_str().unwrap().to_owned(),
                    s.body[1].as_str().unwrap().to_owned(),
                    s.body[2].clone(),
                )
            })
            .collect();
        assert_eq!(
            announced,
            [(
                APPEARANCE_NAMESPACE.to_owned(),
                ACCENT_KEY.to_owned(),
                Value::Variant(Box::new(
                    setting_from(&after, APPEARANCE_NAMESPACE, ACCENT_KEY).unwrap()
                ))
            )]
        );
        assert!(announcements.signals(&after, false, true).is_empty());
    }

    #[test]
    fn portal_publication_creates_a_private_socket_directory_under_umask_002() {
        use std::os::unix::fs::MetadataExt;
        const CHILD: &str = "SEEDDESK_TEST_PORTAL_DIRECTORY_MODE";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "appearance::tests::portal_publication_creates_a_private_socket_directory_under_umask_002"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        unsafe {
            libc::umask(0o002);
        }
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path().join("seeddesk");
        let services = publish(&root).unwrap();
        assert_eq!(
            (
                fs::metadata(&root).unwrap().mode() & 0o777,
                fs::metadata(&services).unwrap().mode() & 0o777
            ),
            (0o700, 0o700)
        );
        publish(&root).unwrap();
    }

    #[test]
    fn portal_and_screensaver_settings_properties_and_idle_inhibit_wire_contracts() {
        let uid = test_dbus::current_uid();
        let (bench, _, portal) = start_portal();
        let screened = bench.socket();
        let screensaver = thread::spawn(move || {
            serve_on_with_inhibitor(
                &screened,
                uid,
                portal_dbus::test_service::endpoint(),
                idle_inhibit::SCREENSAVER_NAME,
                idle_inhibit::Service::for_test(idle_inhibit::SCREENSAVER_NAME),
            )
        });
        let mut program = bench.open();
        for name in [PORTAL_NAME, idle_inhibit::SCREENSAVER_NAME] {
            test_dbus::wait_for_name_owner(&mut program, name, Duration::from_secs(20));
        }

        let wm_ns = "org.gnome.desktop.wm.preferences";
        let layout = Value::Str(":minimize,maximize,close".into());
        for (ns, key, val) in [
            (wm_ns, "button-layout", layout.clone()),
            (
                APPEARANCE_NAMESPACE,
                COLOR_SCHEME_KEY,
                Value::Uint32(COLOR_SCHEME_PREFER_DARK),
            ),
        ] {
            for (member, expected) in [
                ("ReadOne", val.clone()),
                ("Read", Value::Variant(Box::new(val))),
            ] {
                let r = ask(
                    &mut program,
                    member,
                    vec![Value::Str(ns.into()), Value::Str(key.into())],
                );
                assert_eq!(
                    (r.kind, r.body),
                    (
                        MessageKind::MethodReturn,
                        vec![Value::Variant(Box::new(expected))]
                    )
                );
            }
        }
        for namespaces in [vec![], vec![""], vec![wm_ns], vec!["org.gnome.*"]] {
            let r = ask(
                &mut program,
                "ReadAll",
                vec![Value::strings(namespaces.iter().map(|v| (*v).into()))],
            );
            assert_eq!(
                r.body[0]
                    .entry(wm_ns)
                    .and_then(|v| v.entry("button-layout")),
                Some(&layout)
            );
        }
        assert!(ask(
            &mut program,
            "ReadAll",
            vec![Value::strings(["org.freedesktop.*".into()])]
        )
        .body[0]
            .entry(wm_ns)
            .is_none());
        for asked in [
            Value::Array {
                element: "s".to_owned(),
                items: Vec::new(),
            },
            Value::strings([APPEARANCE_NAMESPACE.to_owned()]),
            Value::strings(["org.freedesktop.*".to_owned()]),
        ] {
            let all = ask(&mut program, "ReadAll", vec![asked]);
            assert_eq!(
                all.body[0]
                    .entry(APPEARANCE_NAMESPACE)
                    .and_then(|v| v.entry(COLOR_SCHEME_KEY)),
                Some(&Value::Uint32(COLOR_SCHEME_PREFER_DARK))
            );
        }
        assert_single_error(
            &ask(
                &mut program,
                "ReadOne",
                vec![
                    Value::Str(APPEARANCE_NAMESPACE.into()),
                    Value::Str("unsupported-appearance-key".into()),
                ],
            ),
            "org.freedesktop.portal.Error.NotFound",
        );

        let xml = ask_interface(
            &mut program,
            PORTAL_PATH,
            INTROSPECTABLE_INTERFACE,
            "Introspect",
            Vec::new(),
        )
        .body[0]
            .as_str()
            .unwrap()
            .to_owned();
        assert_introspection(
            &xml,
            &[
                portal_dbus::SCREENCAST_INTERFACE,
                portal_dbus::SCREENSHOT_INTERFACE,
                "PickColor",
                "CreateMonitor",
                "QueryEndResponse",
            ],
            &[],
            None,
        );
        for (interface, expected) in [
            (
                SETTINGS_INTERFACE,
                vec![("version", Value::Uint32(SETTINGS_VERSION))],
            ),
            (
                portal_dbus::FILE_CHOOSER_INTERFACE,
                vec![(
                    "version",
                    Value::Uint32(crate::portal::FILE_CHOOSER_VERSION),
                )],
            ),
            (
                portal_dbus::SCREENCAST_INTERFACE,
                vec![
                    ("version", Value::Uint32(6)),
                    ("AvailableSourceTypes", Value::Uint32(3)),
                    ("AvailableCursorModes", Value::Uint32(3)),
                ],
            ),
            (
                portal_dbus::SCREENSHOT_INTERFACE,
                vec![("version", Value::Uint32(2))],
            ),
            (
                idle_inhibit::PORTAL_INHIBIT_INTERFACE,
                vec![("version", Value::Uint32(INHIBIT_VERSION))],
            ),
        ] {
            assert_properties_contract(
                |m| {
                    Some(vec![ask_interface(
                        &mut program,
                        m.path.as_deref().unwrap(),
                        m.interface.as_deref().unwrap(),
                        m.member.as_deref().unwrap(),
                        m.body.clone(),
                    )])
                },
                &PropertiesContract {
                    sender: ":1.0",
                    path: PORTAL_PATH,
                    interface,
                    expected: &expected,
                    unknown_properties: &[],
                    check_read_only: false,
                    malformed_error: None,
                    foreign_interface: None,
                },
            );
        }

        for index in 0..256 {
            let refused = ask_interface(
                &mut program,
                PORTAL_PATH,
                portal_dbus::SCREENSHOT_INTERFACE,
                "Screenshot",
                vec![Value::Uint32(index)],
            );
            assert_single_error(&refused, "org.freedesktop.portal.Error.InvalidArgument");
        }
        assert_single_error(
            &ask_interface(
                &mut program,
                PORTAL_PATH,
                "org.freedesktop.portal.RemoteDesktop",
                "CreateSession",
                Vec::new(),
            ),
            "org.freedesktop.portal.Error.InvalidArgument",
        );

        let screen_inhibit = test_dbus::ask(
            &mut program,
            idle_inhibit::SCREENSAVER_NAME,
            idle_inhibit::SCREENSAVER_PATH,
            idle_inhibit::SCREENSAVER_INTERFACE,
            "Inhibit",
            vec![
                Value::Str("untrusted application text".into()),
                Value::Str("untrusted reason text".into()),
            ],
        );
        let [Value::Uint32(cookie)] = screen_inhibit.body.as_slice() else {
            panic!("cookie")
        };
        assert!(test_dbus::ask(
            &mut program,
            idle_inhibit::SCREENSAVER_NAME,
            idle_inhibit::SCREENSAVER_PATH,
            idle_inhibit::SCREENSAVER_INTERFACE,
            "UnInhibit",
            vec![Value::Uint32(*cookie)],
        )
        .error_name
        .is_none());

        for flags in [8u32, 4u32] {
            let reply = ask_inhibit(&mut program, "reader_1", "untrusted reason text", flags);
            let [Value::ObjectPath(handle)] = reply.body.as_slice() else {
                panic!("request handle")
            };
            assert!(handle.ends_with("/reader_1"));
            if flags == 8 {
                let req_xml = ask_interface(
                    &mut program,
                    handle,
                    INTROSPECTABLE_INTERFACE,
                    "Introspect",
                    Vec::new(),
                )
                .body[0]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert_introspection(&req_xml, &["org.freedesktop.portal.Request"], &[], None);
            }
            assert!(ask_interface(
                &mut program,
                handle,
                idle_inhibit::PORTAL_REQUEST_INTERFACE,
                "Close",
                Vec::new()
            )
            .error_name
            .is_none());
        }

        drop(program);
        drop(bench);
        assert!(portal.join().unwrap().is_ok());
        assert!(screensaver.join().unwrap().is_ok());
    }

    #[test]
    fn portal_logout_inhibitors_validation_owner_close_and_disconnect_wire_contracts() {
        let (bench, runtime, portal) = start_portal();
        let mut first = bench.open();
        wait_for_portal(&mut first);
        let mut second = bench.open();

        assert_single_error(
            &ask_interface(
                &mut first,
                PORTAL_PATH,
                INHIBIT_INTERFACE,
                "Inhibit",
                vec![Value::Str(String::new()), Value::Uint32(1)],
            ),
            "org.freedesktop.DBus.Error.InvalidArgs",
        );
        for refused in [
            ask_inhibit(&mut first, "token", "reason", 1 << 31),
            ask_inhibit(&mut first, "token", &"r".repeat(MAX_REASON_BYTES + 1), 1),
            ask_inhibit(&mut first, "not-a-token", "reason", 1),
        ] {
            assert_single_error(&refused, "org.freedesktop.portal.Error.InvalidArgument");
        }
        let too_many = Value::Array {
            element: "{sv}".to_owned(),
            items: (0..=MAX_DBUS_OPTIONS)
                .map(|i| {
                    crate::dbus_endpoint::dict_entry(&format!("unknown{i}"), Value::Bool(true))
                })
                .collect(),
        };
        let overlong = "x".repeat(MAX_OPTION_NAME_BYTES + 1);
        for bad_opts in [
            too_many,
            crate::dbus_endpoint::dictionary([
                ("reason", Value::Str("first".into())),
                ("reason", Value::Str("second".into())),
            ]),
            crate::dbus_endpoint::dictionary([(overlong.as_str(), Value::Bool(true))]),
        ] {
            assert_single_error(
                &ask_interface(
                    &mut first,
                    PORTAL_PATH,
                    INHIBIT_INTERFACE,
                    "Inhibit",
                    vec![Value::Str(String::new()), Value::Uint32(1), bad_opts],
                ),
                "org.freedesktop.portal.Error.InvalidArgument",
            );
        }
        assert!(
            seeddesk_core::session_control::read_service_record(&runtime, ServiceKind::Portal)
                .unwrap()
                .is_none()
        );

        let first_handle = ask_inhibit(&mut first, "first", "Saving a document", 1).body[0]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(first_handle.starts_with(&format!("{PORTAL_PATH}/request/")));
        assert_single_error(
            &ask_inhibit(&mut first, "first", "another", 1),
            "org.freedesktop.portal.Error.Exists",
        );
        let second_handle = ask_inhibit(&mut second, "second", "Recording", 1 | 8).body[0]
            .as_str()
            .unwrap()
            .to_owned();

        let req_xml = ask_interface(
            &mut first,
            &first_handle,
            INTROSPECTABLE_INTERFACE,
            "Introspect",
            Vec::new(),
        )
        .body[0]
            .as_str()
            .unwrap()
            .to_owned();
        assert_introspection(
            &req_xml,
            &["org.freedesktop.portal.Request", "method name=\"Close\""],
            &["Response"],
            None,
        );
        assert_eq!(
            ask_interface(
                &mut first,
                &first_handle,
                PEER_INTERFACE,
                "Ping",
                Vec::new()
            )
            .kind,
            MessageKind::MethodReturn
        );
        let record =
            seeddesk_core::session_control::read_service_record(&runtime, ServiceKind::Portal)
                .unwrap()
                .unwrap();
        assert_eq!(
            (
                record.inhibitors.len(),
                record.inhibitors[0].flags,
                record.inhibitors[1].flags
            ),
            (2, 1, 9)
        );

        assert_single_error(
            &ask_interface(
                &mut second,
                &first_handle,
                REQUEST_INTERFACE,
                "Close",
                Vec::new(),
            ),
            "org.freedesktop.DBus.Error.AccessDenied",
        );
        assert_eq!(
            ask_interface(
                &mut first,
                &first_handle,
                REQUEST_INTERFACE,
                "Close",
                Vec::new()
            )
            .kind,
            MessageKind::MethodReturn
        );
        let record =
            seeddesk_core::session_control::read_service_record(&runtime, ServiceKind::Portal)
                .unwrap()
                .unwrap();
        assert_eq!(record.inhibitors, vec![PublishedInhibitor { flags: 9 }]);

        drop(second);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        while seeddesk_core::session_control::read_service_record(&runtime, ServiceKind::Portal)
            .unwrap()
            .is_some()
        {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(deadline),
                "sender disappearance kept inhibitor"
            );
            let _ = ask_interface(
                &mut first,
                PORTAL_PATH,
                PROPERTIES_INTERFACE,
                "Get",
                vec![
                    Value::Str(INHIBIT_INTERFACE.into()),
                    Value::Str("version".into()),
                ],
            );
        }
        assert_single_error(
            &ask_interface(
                &mut first,
                &second_handle,
                REQUEST_INTERFACE,
                "Close",
                Vec::new(),
            ),
            "org.freedesktop.DBus.Error.UnknownObject",
        );

        drop(first);
        drop(bench);
        assert!(portal.join().unwrap().is_ok());
    }

    #[test]
    fn appearance_store_changes_reach_private_buses_and_ignore_global_moves() {
        use seeddesk_ui::appearance::{
            Accent, InterfaceFont, MonospaceFont, Preferences, Snapshot, Store, TextSize,
        };
        let setting_changed_match =
            "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged'";
        let prefs = Preferences {
            accent: Accent::from_rgb([184, 157, 246]),
            interface_font: InterfaceFont::Serif,
            monospace_font: MonospaceFont::Bold,
            text_size: TextSize::LARGEST,
            ..Preferences::default()
        };

        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("preferences"));
        let mut fixture = AppearanceBuses::new();
        let mut programs = Vec::new();
        for _ in 0..2 {
            let mut p = fixture.spawn_with_store(store.clone());
            test_dbus::add_match(&mut p, setting_changed_match);
            programs.push(p);
        }
        let saved = store.commit(0, prefs.clone()).unwrap();
        for p in &mut programs {
            wait_for_setting_changes(p, &saved, 4, true);
            let dark = ask(
                p,
                "ReadOne",
                vec![
                    Value::Str(APPEARANCE_NAMESPACE.into()),
                    Value::Str(COLOR_SCHEME_KEY.into()),
                ],
            );
            assert_eq!(dark.body, vec![Value::Variant(Box::new(Value::Uint32(1)))]);
        }
        let mut p3 = fixture.spawn_with_store(store.clone());
        for (ns, key) in APPEARANCE_KEYS {
            let val = ask(
                &mut p3,
                "ReadOne",
                vec![Value::Str((*ns).into()), Value::Str((*key).into())],
            );
            assert_eq!(
                val.body,
                vec![Value::Variant(Box::new(
                    setting_from(&saved, ns, key).unwrap()
                ))]
            );
        }
        for accent in [
            Accent::ORIGINAL,
            Accent::from_rgb([184, 157, 246]),
            Accent::from_rgb([0, 0, 0]),
            Accent::from_rgb([255, 255, 255]),
        ] {
            for (theme, scheme) in [("original", 1), ("paper", 2)] {
                let cand = Snapshot {
                    preferences: Preferences {
                        accent,
                        theme: seeddesk_ui::appearance::theme::ThemeName::new(theme).unwrap(),
                        ..Preferences::default()
                    },
                    ..Snapshot::default()
                };
                assert_eq!(
                    setting_from(&cand, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY),
                    Some(Value::Uint32(scheme))
                );
            }
        }
        test_dbus::add_match(&mut p3, setting_changed_match);
        programs.push(p3);
        let paper = store
            .commit(
                saved.revision,
                Preferences {
                    theme: seeddesk_ui::appearance::theme::ThemeName::new("paper").unwrap(),
                    ..saved.preferences.clone()
                },
            )
            .unwrap();
        assert_eq!(
            paper.scheme(),
            seeddesk_ui::appearance::theme::Scheme::Light
        );
        for p in &mut programs {
            let received = wait_for_setting_changes(p, &paper, 2, false);
            assert!(received.contains(&(APPEARANCE_NAMESPACE.into(), COLOR_SCHEME_KEY.into())));
            assert!(received.contains(&(APPEARANCE_NAMESPACE.into(), ACCENT_KEY.into())));
            let light = ask(
                p,
                "ReadOne",
                vec![
                    Value::Str(APPEARANCE_NAMESPACE.into()),
                    Value::Str(COLOR_SCHEME_KEY.into()),
                ],
            );
            assert_eq!(light.body, vec![Value::Variant(Box::new(Value::Uint32(2)))]);
        }

        let iso_dir = tempfile::tempdir().unwrap();
        let iso_store = Store::new(iso_dir.path().join("preferences"));
        let mut iso_prog = fixture.spawn_with_store(iso_store.clone());
        test_dbus::add_match(&mut iso_prog, setting_changed_match);
        seeddesk_ui::appearance::adopt(Snapshot {
            preferences: prefs.clone(),
            ..Snapshot::default()
        });
        let iso_saved = iso_store.commit(0, prefs).unwrap();
        wait_for_setting_changes(&mut iso_prog, &iso_saved, 4, false);
        seeddesk_ui::appearance::adopt(Snapshot::default());
        let accent = ask(
            &mut iso_prog,
            "ReadOne",
            vec![
                Value::Str(APPEARANCE_NAMESPACE.into()),
                Value::Str(ACCENT_KEY.into()),
            ],
        );
        assert_eq!(
            accent.body,
            vec![Value::Variant(Box::new(
                setting_from(&iso_saved, APPEARANCE_NAMESPACE, ACCENT_KEY).unwrap()
            ))]
        );
    }
}
