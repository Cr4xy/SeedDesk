//! Capability-driven Bubblewrap app sandbox (v1) for asset-repository apps.
//!
//! Confined launches keep `session-bus-holder` running unconfined in the
//! launch's outer mount namespace so `dbus-daemon`, `xdg-document-portal`
//! (`--document-services`), and broker `service_principals` registration
//! continue working identically; Bubblewrap wraps only the application program
//! after `session-bus-holder`'s `--` separator.
//!
//! The holder is told the launch is sandboxed (`--app-sandbox=`). It then runs
//! the bus daemon on a configuration of its own, listening in the launch's
//! private folder ([`app_sandbox_launch`]), which the sandbox never binds, and
//! gives the program only a filtering `xdg-dbus-proxy` in its own Bubblewrap.
//! Application cooperation stays off for these launches, while registering the
//! bus with the broker stays mandatory: document mediation depends on it.

use super::application_gpu_access::gpu_bind_arguments;
use super::*;
use crate::desktop_protocol::{
    AppCapabilities, HidDeviceCapability, NetworkCapability, SessionHidDevice,
    MAX_LAUNCH_PARAMETER_BYTES, REPOSITORY_APP_OPEN_PATH_PARAMETER,
};
use seeddesk_core::{
    app_sandbox_launch,
    dbus::{
        Connection as DbusConnection, Message as DbusMessage, Value as DbusValue, BUS_INTERFACE,
        BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
    },
    descriptor_slots::Slot,
    egress_proxy::{DomainEgressPolicy, HostEgressServer, LoopbackBridge},
    sandbox::USER_NAMESPACE_EXEC,
};
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::{CommandExt, ExitStatusExt},
        },
    },
    sync::atomic::AtomicI32,
};

/// Early-dispatch CLI flag on the `seeddesk` binary that starts an in-sandbox
/// loopback HTTP `CONNECT` bridge pointing at a bind-mounted host egress Unix
/// socket, exports proxy environment variables, and runs the target program.
pub const APP_EGRESS_LAUNCHER_ARGUMENT: &str = "--seeddesk-app-egress-launcher";

/// Early-dispatch flag run first inside a sandbox opened on a file or folder: verifies the mounted
/// object matches what the broker checked, then execs the app (`run_app_open_path_check`).
pub const APP_OPEN_PATH_CHECK_ARGUMENT: &str = "--seeddesk-app-open-path-check";

#[path = "home_assembly.rs"]
mod home_assembly;
pub use home_assembly::{run_app_home_assembly, APP_HOME_ASSEMBLY_ARGUMENT};

#[path = "open_path_target.rs"]
mod open_path_target;
pub use open_path_target::run_app_open_path_check;
#[cfg(test)]
pub(super) use open_path_target::walk_open_path;
pub(super) use open_path_target::{OpenPathQuestion, OpenPathTarget};

/// Broker endpoints withheld from sandboxes because they trust any caller of the shared account
/// UID; apps use the bus proxy and sound filter instead, while the outer holder keeps bus-service
/// endpoints (`launch_broker_endpoints`).
pub(super) const WITHHELD_BROKER_ENDPOINTS: [&str; 6] = [
    session_control::NOTIFY_SOCKET_ENV,
    IDLE_INHIBITOR_BROKER_ENV,
    APPLICATION_NETWORK_ACCOUNTING_ENV,
    PROCESS_IO_ACCOUNTING_ENV,
    crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV,
    "PIPEWIRE_RUNTIME_DIR",
];

pub(super) const BUBBLEWRAP_PATH: &str = "/usr/bin/bwrap";

const SOCKET_DIRECTORY_ARGUMENT_PREFIX: &str = "--socket-directory=";
const DENY_KEYRING_ARGUMENT: &str = "--deny-keyring";
const COOPERATION_REGISTRY_ARGUMENT_PREFIX: &str = "--cooperation-registry=";
const COOPERATION_DISABLED_ARGUMENT: &str = "--cooperation=disabled";
/// The holder must register its bus with the broker or refuse to start.
const REQUIRE_BUS_REGISTRATION_ARGUMENT: &str = "--require-bus-registration";
/// Names the launch's private folder: the holder runs the sandbox's bus there
/// and fronts it with a sandboxed proxy carrying the folder's identity file.
const APP_SANDBOX_ARGUMENT_PREFIX: &str = "--app-sandbox=";
/// The holder connects the sandbox's own network namespace to the network
/// before the program runs.
const SANDBOX_INTERNET_ARGUMENT: &str = "--sandbox-internet";
/// This computer's resolver configuration, whose search domains a sandbox
/// with internet access keeps.
const HOST_RESOLVER: &str = "/etc/resolv.conf";
const MAX_HOST_RESOLVER_BYTES: u64 = 64 * 1024;
const APP_DATA_RELATIVE: &str = ".local/share/seeddesk/app-data";
const APP_IPC_HOST_RELATIVE: &str = ".local/state/seeddesk/app-ipc";
const APP_IPC_RUNTIME_DIR_NAME: &str = "seeddesk-app-ipc";
const APP_IPC_ENV: &str = "SEEDDESK_APP_IPC_DIR";
const ATTENTION_SUBSCRIPTIONS_ENV: &str = "SEEDDESK_ATTENTION_SUBSCRIPTIONS";
const MUTATOR_EVENTS_RELATIVE: &str = ".local/state/seeddesk/mutator-events";
const WARNINGS_HOST_RELATIVE: &str = ".local/state/seeddesk/warnings";
/// Uses a new top-level dir (`by-repository`) instead of `by-app/<id>` so older SeedDesk builds
/// never bind this layout (a repo named like an app id would otherwise expose it); old
/// `by-app`/`dismissed-by-app` dirs are left untouched.
const WARNINGS_BY_REPOSITORY_DIR_NAME: &str = "by-repository";
const WARNINGS_DISMISSED_DIR_NAME: &str = "dismissed";
/// Where the desktop keeps each sandboxed app's dismissals, beside the apps'
/// own folders and outside every folder an app can write.
const WARNINGS_DISMISSED_BY_REPOSITORY_DIR_NAME: &str = "dismissed-by-repository";
use seeddesk_core::protected_places::{LOCK_CARDS_HOST_RELATIVE, SEEDDESK_OWN_FOLDERS_RELATIVE};
const LOCK_CARDS_BY_REPOSITORY_DIR_NAME: &str = "by-repository";
const MAX_LEGACY_SEED_FILES: usize = 10_000;
const MAX_LEGACY_SEED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_LEGACY_SEED_DEPTH: usize = 16;
const FLATPAK_INFO_SANDBOX_PATH: &str = "/.flatpak-info";
const FLATPAK_DOC_SANDBOX_PATH: &str = "/run/flatpak/doc";
const EGRESS_SOCKET_FILENAME: &str = "egress.sock";
/// The launch's sound filter, in its private folder: the sandbox sees it only
/// where a Pulse client looks for its server.
const SOUND_SOCKET_FILENAME: &str = "sound";
const SANDBOX_PULSE_DIRECTORY: &str = "pulse";
const SANDBOX_PULSE_SOCKET: &str = "native";
const LAUNCH_BUS_DIR_NAME: &str = "bus";

const SYSTEM_ALIASES: [&str; 4] = ["/bin", "/lib", "/lib64", "/sbin"];
const READ_ONLY_ETC_AND_CACHE: [&str; 11] = [
    "/etc/ld.so.cache",
    "/etc/fonts",
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
    "/etc/localtime",
    "/etc/passwd",
    "/etc/group",
    "/etc/nsswitch.conf",
    "/etc/alternatives",
    "/var/cache/fontconfig",
];
const READ_ONLY_HOME_OVERLAYS: [&str; 4] = [
    ".config/seeddesk/appearance",
    ".local/share/seeddesk/asset-themes",
    ".local/share/themes",
    ".local/share/fonts",
];

const DOCUMENTS_NAME: &str = "org.freedesktop.portal.Documents";
const DOCUMENTS_PATH: &str = "/org/freedesktop/portal/documents";
const DOCUMENTS_INTERFACE: &str = "org.freedesktop.portal.Documents";
const DOCUMENTS_MINIMUM_VERSION: u32 = 4;
const DOCUMENT_FLAG_REUSE_EXISTING: u32 = 1;
const DOCUMENT_FLAG_PERSISTENT: u32 = 2;
const DOCUMENT_FLAG_AS_NEEDED_BY_APP: u32 = 4;
const DOCUMENT_FLAG_DIRECTORY: u32 = 8;
const MAX_DOCUMENT_ID_BYTES: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApplicationSandboxMetadata {
    pub(super) repository_name: String,
    pub(super) application_id: String,
    pub(super) trust: RepositoryTrust,
    pub(super) capabilities: AppCapabilities,
}

impl ApplicationSandboxMetadata {
    pub(super) fn mode(&self) -> SandboxMode {
        sandbox_mode(self.trust, &self.capabilities)
    }

    pub(super) fn is_confined(&self) -> bool {
        self.mode() == SandboxMode::Confined
    }

    pub(super) fn flatpak_app_id(&self) -> String {
        app_sandbox_launch::sandbox_flatpak_app_id(&self.repository_name, &self.application_id)
    }

    pub(super) fn hid_devices(&self) -> Vec<SessionHidDevice> {
        self.capabilities
            .hid
            .iter()
            .map(|device| SessionHidDevice {
                vendor: device.vendor,
                product: device.product,
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SandboxMode {
    /// App explicitly declared `host_access = true`: runs unconfined on host.
    UnconfinedHost,
    Confined,
}

#[must_use]
pub(super) fn sandbox_mode(trust: RepositoryTrust, capabilities: &AppCapabilities) -> SandboxMode {
    if !capabilities.confined() {
        return SandboxMode::UnconfinedHost;
    }
    match trust {
        RepositoryTrust::External | RepositoryTrust::CoDev => SandboxMode::Confined,
    }
}

/// Host-side resources owned for the lifetime of one confined launch (such as
/// a domain-allowlist `HostEgressServer`).
///
/// Dropping this hands the launch's egress server and sound filter to a
/// teardown thread of their own, which shuts them down and removes their
/// sockets; the broker's loop never waits for that, however slow a name
/// lookup or a sound server is. A teardown that ends after the launch's
/// private folder was removed finds its sockets gone: both drops check that
/// the path is a socket before removing it, and launch folders are named by
/// a serial one broker never reuses. A field whose teardown can block joins
/// the other two on that thread; one that must end before the loop goes on,
/// like the launch's open path, stays where the guard is dropped.
pub(super) struct AppSandboxGuard {
    _egress_server: Option<HostEgressServer>,
    _sound_filter: Option<seeddesk_sound::filter::SoundFilter>,
    /// The object the launch was opened on ([`OpenPathTarget::object`]),
    /// held while the app runs and never handed to any process.
    _open_path: Option<OwnedFd>,
}

impl Drop for AppSandboxGuard {
    fn drop(&mut self) {
        let egress = self._egress_server.take();
        let sound = self._sound_filter.take();
        if egress.is_none() && sound.is_none() {
            return;
        }
        // A thread that cannot be made drops both here, as the guard always
        // did.
        if let Err(error) = thread::Builder::new()
            .name("seeddesk-sandbox-teardown".to_owned())
            .spawn(move || drop((egress, sound)))
        {
            warn!(event = "sandbox_teardown_inline", %error);
        }
    }
}

pub(super) struct RunningSandbox {
    // Keep the actual launch's grants even when an update changes the catalogue.
    pub(super) inspect_desktop: bool,
    pub(super) control_desktop: bool,
    /// The network this launch was approved for. Every way of making another
    /// program send for it (a link, a file handed over, an email, remote
    /// control) is held to it, per request, in the desktop generation.
    pub(super) network: NetworkCapability,
    // Set only after every proxy worker has stopped. A retry during
    // shutdown must not be mistaken for an already offline launch.
    offline: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) app_id: String,
    /// The program the launch runs inside the sandbox. Every call it makes
    /// reaches the desktop through its bus proxy, so this, not the proxy's
    /// file, is what names it to the person.
    pub(super) program: PathBuf,
    pub(super) hid_devices: Vec<SessionHidDevice>,
    /// Raw HID nodes bound into this launch's static `/dev` at preparation time; background halves
    /// are replaced if matching nodes change later (`hid_nodes_changed`).
    pub(super) hid_nodes: Vec<PathBuf>,
    pub(super) _guard: AppSandboxGuard,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AppIpcMount {
    pub(super) channel: String,
    pub(super) host_dir: PathBuf,
    pub(super) home_state_dest: PathBuf,
    pub(super) runtime_dest: PathBuf,
}

pub(super) struct PreparedAppSandbox {
    pub(super) metadata: ApplicationSandboxMetadata,
    pub(super) app_id: String,
    pub(super) bus_directory: PathBuf,
    /// The launch's private folder beside its runtime folder, which the
    /// sandbox never binds ([`app_sandbox_launch`]).
    pub(super) private_directory: PathBuf,
    /// The sandbox's identity, bound read-only at `/.flatpak-info`.
    pub(super) flatpak_info: PathBuf,
    /// The bus daemon's runtime folder; its document portal mounts below it.
    pub(super) daemon_runtime: PathBuf,
    pub(super) app_data_dir: PathBuf,
    pub(super) warnings_dir: PathBuf,
    /// The app's dismissals as the desktop mirrors them, in a folder of the
    /// desktop's own, bound read-only into the app's warnings folder.
    pub(super) dismissals_dir: PathBuf,
    pub(super) lock_cards_dir: PathBuf,
    pub(super) egress_socket: Option<PathBuf>,
    pub(super) resolver: Option<PathBuf>,
    pub(super) sound_socket: Option<PathBuf>,
    pub(super) app_ipc_mounts: Vec<AppIpcMount>,
    pub(super) app_ipc_runtime_root: Option<PathBuf>,
    /// The raw HID nodes the root service's check granted as the launch was
    /// prepared ([`Self::with_granted_hid_nodes`]). Only these of the app's
    /// declared devices are bound into the sandbox.
    pub(super) granted_hid_nodes: BTreeSet<hardware_state::hid::HidNodeIdentity>,
    /// Granted raw HID nodes matching declared devices at prepare time before bwrap args bind
    /// current matches; any mismatch from hotplug or grants in between safely replaces a background
    /// half without exposing ungranted devices.
    pub(super) hid_nodes: Vec<PathBuf>,
    pub(super) program: PathBuf,
    pub(super) open_path: Option<OpenPathTarget>,
    pub(super) guard: AppSandboxGuard,
}

impl RunningSandbox {
    /// Permanently give up this launch's domain proxy. Unrestricted
    /// networking has no such proxy and must never acknowledge this.
    pub(super) fn disconnect_domains(&mut self, connection: OwnedFd) {
        const OK: &[u8] = br#"{"version":1,"offline":true}"#;
        let socket = crate::socket_end::EndOnDrop::new(connection);
        let Some(server) = self._guard._egress_server.take() else {
            let answer: &[u8] = if self.offline.load(std::sync::atomic::Ordering::Acquire) {
                OK
            } else {
                br#"{"version":1,"offline":false}"#
            };
            let _ = seeddesk_core::desktop_service::answer_call(&socket, answer);
            return;
        };
        let offline = self.offline.clone();
        if let Err(error) = thread::Builder::new()
            .name("sandbox-disconnect".into())
            .spawn(move || {
                drop(server);
                offline.store(true, std::sync::atomic::Ordering::Release);
                let _ = seeddesk_core::desktop_service::answer_call(&socket, OK);
            })
        {
            warn!(event = "sandbox_disconnect_failed", %error);
        }
    }

    /// A sandbox the headless harness records for a launch whose program it
    /// never started: the broker then treats the launch as confined, as it
    /// does a launch it built a sandbox for, with nothing held for it.
    #[cfg(test)]
    pub(super) fn for_harness(app_id: &str, program: &Path) -> Self {
        Self {
            inspect_desktop: false,
            control_desktop: false,
            network: NetworkCapability::None,
            offline: Default::default(),
            app_id: app_id.to_owned(),
            program: program.to_owned(),
            hid_devices: Vec::new(),
            hid_nodes: Vec::new(),
            _guard: AppSandboxGuard {
                _egress_server: None,
                _sound_filter: None,
                _open_path: None,
            },
        }
    }

    pub(super) fn caller_program(&self) -> Option<String> {
        (!self.program.as_os_str().is_empty())
            .then(|| bounded_program(self.program.display().to_string()))
    }
}

impl PreparedAppSandbox {
    pub(super) fn into_running(self) -> RunningSandbox {
        let hid_devices = self.metadata.hid_devices();
        let mut guard = self.guard;
        guard._open_path = self.open_path.map(|target| target.object);
        RunningSandbox {
            inspect_desktop: self.metadata.capabilities.inspect_desktop,
            control_desktop: self.metadata.capabilities.control_desktop,
            network: self.metadata.capabilities.network.clone(),
            offline: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(matches!(
                self.metadata.capabilities.network,
                NetworkCapability::None
            ))),
            app_id: self.app_id,
            program: self.program,
            hid_devices,
            hid_nodes: self.hid_nodes,
            _guard: guard,
        }
    }

    pub(super) fn with_program(mut self, program: &Path) -> Self {
        self.program = program.to_owned();
        self
    }

    /// Finds the file or folder a launch is opened on, when its parameters
    /// name one, walking the path from `/` ([`open_path_target::walk_open_path`]).
    /// `confirmed` is the place the person agreed to open after being told
    /// the path leads there through a link or touches SeedDesk's own places.
    pub(super) fn with_open_path(
        mut self,
        parameters: &BTreeMap<String, Vec<u8>>,
        session_home: &Path,
        confirmed: Option<&Path>,
        kept_open_paths: &[seeddesk_core::desktop_protocol::KeptOpenPath],
        places: impl FnOnce() -> seeddesk_core::protected_places::ProtectedPlaces,
    ) -> Result<Self> {
        if let Some(raw) = parameters
            .get(REPOSITORY_APP_OPEN_PATH_PARAMETER)
            .or_else(|| parameters.get("open_path"))
        {
            let places = places();
            self.open_path = Some(open_path_target::walk_open_path(
                raw,
                session_home,
                confirmed,
                &places,
                kept_open_paths,
            )?);
        }
        Ok(self)
    }

    /// Starts a per-launch sound filter in front of `upstream` (playback for all, recording only if
    /// declared, no server control); uses the deterministic repo+app id so sound servers remember
    /// per-app volume and output.
    pub(super) fn with_sound(mut self, upstream: &Path) -> Result<Self> {
        let socket = self.private_directory.join(SOUND_SOCKET_FILENAME);
        let filter = seeddesk_sound::filter::SoundFilter::start(
            &socket,
            upstream,
            seeddesk_sound::filter::SoundPolicy {
                recording: self.metadata.capabilities.recording,
                launch: self.app_id.as_str().into(),
            },
        )
        .context("start the sandboxed application's sound filter")?;
        self.sound_socket = Some(socket);
        self.guard._sound_filter = Some(filter);
        Ok(self)
    }

    pub(super) fn with_granted_hid_nodes(
        mut self,
        granted: BTreeSet<hardware_state::hid::HidNodeIdentity>,
    ) -> Self {
        self.hid_nodes = matching_hidraw_nodes(
            Path::new(HOST_HIDRAW_CLASS_DIRECTORY),
            Path::new(HOST_DEVICE_DIRECTORY),
            &self.metadata.capabilities.hid,
            &granted,
        );
        self.granted_hid_nodes = granted;
        self
    }

    pub(super) fn into_guard(self) -> AppSandboxGuard {
        let mut guard = self.guard;
        guard._open_path = self.open_path.map(|target| target.object);
        guard
    }
}

pub(super) fn prepare_app_sandbox(
    metadata: &ApplicationSandboxMetadata,
    session_home: &Path,
    session_uid: u32,
    launch_runtime: &Path,
) -> Result<PreparedAppSandbox> {
    prepare_app_sandbox_with_egress_starter(
        metadata,
        session_home,
        session_uid,
        launch_runtime,
        |socket_path, policy| HostEgressServer::start(socket_path, policy, None),
    )
}

fn prepare_app_sandbox_with_egress_starter(
    metadata: &ApplicationSandboxMetadata,
    session_home: &Path,
    session_uid: u32,
    launch_runtime: &Path,
    start_egress: impl FnOnce(&Path, DomainEgressPolicy) -> Result<HostEgressServer>,
) -> Result<PreparedAppSandbox> {
    ensure!(
        metadata.is_confined(),
        "prepare_app_sandbox called for non-confined application {:?}",
        metadata.application_id
    );
    ensure_bwrap_available()?;
    validate_single_path_component(&metadata.repository_name, "repository name")?;
    validate_single_path_component(&metadata.application_id, "application identifier")?;
    ensure!(
        session_home.is_absolute() && session_home != Path::new("/"),
        "session home must be an absolute non-root directory"
    );
    ensure!(
        launch_runtime.is_absolute() && launch_runtime != Path::new("/"),
        "launch runtime directory must be an absolute non-root directory"
    );

    let app_id = metadata.flatpak_app_id();

    let bus_directory = launch_runtime.join(LAUNCH_BUS_DIR_NAME);
    ensure_private_directory(&bus_directory, session_uid, "sandbox bus directory")?;

    // Outside every folder the sandbox binds, so nothing inside can rewrite
    // the identity its bus proxy and portals see. It goes with the runtime
    // folder (`remove_application_runtime_directory`).
    let private_directory = app_sandbox_launch::private_directory(launch_runtime)
        .context("the launch runtime directory has no name for its private folder")?;
    ensure_fresh_private_directory(&private_directory, session_uid)?;
    let flatpak_info = private_directory.join(app_sandbox_launch::IDENTITY);
    write_flatpak_info(&flatpak_info, &app_id)?;
    if metadata.capabilities.tray {
        fs::File::create_new(private_directory.join(app_sandbox_launch::TRAY))?;
    }
    for name in [
        app_sandbox_launch::BUS_DIRECTORY,
        app_sandbox_launch::RUNTIME_DIRECTORY,
    ] {
        ensure_private_directory(
            &private_directory.join(name),
            session_uid,
            "sandbox launch private folder",
        )?;
    }
    let daemon_runtime = private_directory.join(app_sandbox_launch::RUNTIME_DIRECTORY);
    let resolver = matches!(metadata.capabilities.network, NetworkCapability::Internet)
        .then(|| write_sandbox_resolver(&private_directory))
        .transpose()?;

    // A co-developed app's earlier data is copied only into a home this
    // launch has just created. A home that already exists is the app's own,
    // whatever it holds, and is never added to.
    let app_data_dir = {
        let _seeding = SeedingClaim::wait_for(
            session_home
                .join(APP_DATA_RELATIVE)
                .join(&metadata.repository_name)
                .join(&metadata.application_id),
        );
        let (app_data_dir, created) = ensure_private_app_data_dir(
            session_home,
            session_uid,
            &metadata.repository_name,
            &metadata.application_id,
        )?;
        if created && metadata.trust == RepositoryTrust::CoDev {
            seed_codev_legacy_data_once(
                session_home,
                session_uid,
                &metadata.application_id,
                &app_data_dir,
            )?;
        }
        app_data_dir
    };

    let warnings_dir = ensure_private_warnings_by_repository_dir(
        session_home,
        session_uid,
        &metadata.repository_name,
        &metadata.application_id,
    )?;
    let dismissals_dir = ensure_private_dismissals_by_repository_dir(
        session_home,
        session_uid,
        &metadata.repository_name,
        &metadata.application_id,
    )?;
    let lock_cards_dir = ensure_private_lock_cards_by_repository_dir(
        session_home,
        session_uid,
        &metadata.repository_name,
        &metadata.application_id,
    )?;

    let mut app_ipc_mounts = Vec::new();
    let app_ipc_runtime_root = if metadata.capabilities.app_ipc.is_empty() {
        None
    } else {
        let runtime_root = launch_runtime.join(APP_IPC_RUNTIME_DIR_NAME);
        ensure_private_directory(&runtime_root, session_uid, "sandbox app-ipc runtime root")?;
        for channel in &metadata.capabilities.app_ipc {
            validate_single_path_component(channel, "app-ipc channel")?;
            let host_dir = ensure_private_app_ipc_dir(session_home, session_uid, channel)?;
            let runtime_dest = runtime_root.join(channel);
            ensure_private_directory(&runtime_dest, session_uid, "sandbox app-ipc mountpoint")?;
            let home_state_dest = session_home.join(".local/state").join(channel);
            app_ipc_mounts.push(AppIpcMount {
                channel: channel.clone(),
                host_dir,
                home_state_dest,
                runtime_dest,
            });
        }
        Some(runtime_root)
    };

    let (egress_socket, egress_server) = match &metadata.capabilities.network {
        NetworkCapability::Domains { domains } => {
            let policy = DomainEgressPolicy::allow_only(domains.iter().cloned())
                .context("build domain egress allowlist policy")?;
            let socket_path = launch_runtime.join(EGRESS_SOCKET_FILENAME);
            let server = start_egress(&socket_path, policy)
                .context("start host-side domain egress proxy for sandboxed application")?;
            (Some(socket_path), Some(server))
        }
        NetworkCapability::None | NetworkCapability::Internet => (None, None),
    };

    Ok(PreparedAppSandbox {
        metadata: metadata.clone(),
        app_id,
        bus_directory,
        private_directory,
        flatpak_info,
        daemon_runtime,
        app_data_dir,
        warnings_dir,
        dismissals_dir,
        lock_cards_dir,
        egress_socket,
        resolver,
        sound_socket: None,
        app_ipc_mounts,
        app_ipc_runtime_root,
        granted_hid_nodes: BTreeSet::new(),
        hid_nodes: Vec::new(),
        program: PathBuf::new(),
        open_path: None,
        guard: AppSandboxGuard {
            _egress_server: egress_server,
            _sound_filter: None,
            _open_path: None,
        },
    })
}

/// Writes the resolver configuration of a sandbox with internet access into
/// the launch's private folder, which nothing inside can write.
fn write_sandbox_resolver(private_directory: &Path) -> Result<PathBuf> {
    let host = fs::File::open(HOST_RESOLVER)
        .and_then(|file| {
            let mut text = String::new();
            std::io::Read::read_to_string(
                &mut std::io::Read::take(file, MAX_HOST_RESOLVER_BYTES),
                &mut text,
            )
            .map(|_| text)
        })
        .unwrap_or_default();
    let path = private_directory.join(app_sandbox_launch::RESOLVER);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .with_context(|| format!("write the sandbox resolver {}", path.display()))?;
    std::io::Write::write_all(
        &mut file,
        app_sandbox_launch::resolver_text(&host).as_bytes(),
    )
    .context("write the sandbox resolver")?;
    Ok(path)
}

fn validate_single_path_component(value: &str, label: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.contains(['/', '\\', '\0'])
            && matches!(
                Path::new(value).components().collect::<Vec<_>>().as_slice(),
                [std::path::Component::Normal(_)]
            ),
        "invalid {label} {value:?} for sandbox storage"
    );
    Ok(())
}

fn ensure_owned_real_dir(
    path: &Path,
    expected_uid: u32,
    label: &str,
    mode_0700: bool,
) -> Result<bool> {
    let created = match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => {
            return Err(error).with_context(|| format!("create {label} {}", path.display()))
        }
    };
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    ensure!(
        !metadata.file_type().is_symlink() && metadata.is_dir(),
        "{label} {} must be a real directory (not a symlink)",
        path.display()
    );
    ensure!(
        metadata.uid() == expected_uid,
        "{label} {} must be owned by uid {expected_uid}",
        path.display()
    );
    if mode_0700 && (metadata.mode() & 0o7777) != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {label} {} to 0700", path.display()))?;
    }
    Ok(created)
}

/// A launch's private folder is new: one an earlier broker of this session
/// left beside a reused runtime name is removed first.
fn ensure_fresh_private_directory(path: &Path, expected_uid: u32) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(path)
                .with_context(|| format!("remove a stale sandbox folder {}", path.display()))?;
        }
        Ok(_) => fs::remove_file(path)
            .with_context(|| format!("remove a stale sandbox folder {}", path.display()))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {}", path.display()));
        }
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(path)
        .with_context(|| format!("create the sandbox launch folder {}", path.display()))?;
    ensure_private_directory(path, expected_uid, "sandbox launch private folder")
}

pub(super) fn remove_private_directory(runtime: &Path) {
    let Some(directory) = app_sandbox_launch::private_directory(runtime) else {
        return;
    };
    if let Err(error) = fs::remove_dir_all(&directory) {
        if error.kind() != io::ErrorKind::NotFound {
            warn!(event = "sandbox_private_folder_cleanup_failed", %error);
        }
    }
}

fn ensure_private_directory(path: &Path, expected_uid: u32, label: &str) -> Result<()> {
    ensure_owned_real_dir(path, expected_uid, label, true).map(|_| ())
}

fn ensure_private_app_data_dir(
    session_home: &Path,
    expected_uid: u32,
    repository_name: &str,
    application_id: &str,
) -> Result<(PathBuf, bool)> {
    let mut current = session_home.to_path_buf();
    let mut created = false;
    for (component, strict_mode) in [
        (".local", false),
        ("share", false),
        ("seeddesk", false),
        ("app-data", true),
        (repository_name, true),
        (application_id, true),
    ] {
        current.push(component);
        created = ensure_owned_real_dir(
            &current,
            expected_uid,
            "app sandbox data directory",
            strict_mode,
        )?;
    }
    debug_assert_eq!(
        current,
        session_home
            .join(APP_DATA_RELATIVE)
            .join(repository_name)
            .join(application_id)
    );
    Ok((current, created))
}

fn ensure_private_app_ipc_dir(
    session_home: &Path,
    expected_uid: u32,
    channel: &str,
) -> Result<PathBuf> {
    let mut current = session_home.to_path_buf();
    for (component, strict_mode) in [
        (".local", false),
        ("state", false),
        ("seeddesk", false),
        ("app-ipc", true),
        (channel, true),
    ] {
        current.push(component);
        ensure_owned_real_dir(
            &current,
            expected_uid,
            "app sandbox ipc directory",
            strict_mode,
        )?;
    }
    debug_assert_eq!(
        current,
        session_home.join(APP_IPC_HOST_RELATIVE).join(channel)
    );
    Ok(current)
}

fn ensure_private_warnings_by_repository_dir(
    session_home: &Path,
    expected_uid: u32,
    repository_name: &str,
    application_id: &str,
) -> Result<PathBuf> {
    let mut current = session_home.to_path_buf();
    for (component, strict_mode) in [
        (".local", false),
        ("state", false),
        ("seeddesk", false),
        ("warnings", false),
        (WARNINGS_BY_REPOSITORY_DIR_NAME, true),
        (repository_name, true),
        (application_id, true),
    ] {
        current.push(component);
        ensure_owned_real_dir(
            &current,
            expected_uid,
            "app sandbox warnings directory",
            strict_mode,
        )?;
    }
    debug_assert_eq!(
        current,
        session_home
            .join(WARNINGS_HOST_RELATIVE)
            .join(WARNINGS_BY_REPOSITORY_DIR_NAME)
            .join(repository_name)
            .join(application_id)
    );
    Ok(current)
}

/// The folder the desktop mirrors one sandboxed app's dismissals into. It
/// lies beside the apps' warnings folders rather than in the app's own, so
/// the app reads its dismissals there and cannot change what that folder is.
fn ensure_private_dismissals_by_repository_dir(
    session_home: &Path,
    expected_uid: u32,
    repository_name: &str,
    application_id: &str,
) -> Result<PathBuf> {
    let mut current = session_home.to_path_buf();
    for (component, strict_mode) in [
        (".local", false),
        ("state", false),
        ("seeddesk", false),
        ("warnings", false),
        (WARNINGS_DISMISSED_BY_REPOSITORY_DIR_NAME, true),
        (repository_name, true),
        (application_id, true),
    ] {
        current.push(component);
        ensure_owned_real_dir(
            &current,
            expected_uid,
            "app sandbox dismissals directory",
            strict_mode,
        )?;
    }
    debug_assert_eq!(
        current,
        session_home
            .join(WARNINGS_HOST_RELATIVE)
            .join(WARNINGS_DISMISSED_BY_REPOSITORY_DIR_NAME)
            .join(repository_name)
            .join(application_id)
    );
    Ok(current)
}

fn ensure_private_lock_cards_by_repository_dir(
    session_home: &Path,
    expected_uid: u32,
    repository_name: &str,
    application_id: &str,
) -> Result<PathBuf> {
    let mut current = session_home.to_path_buf();
    for (component, strict_mode) in [
        (".local", false),
        ("state", false),
        ("seeddesk-lock-cards", false),
        (LOCK_CARDS_BY_REPOSITORY_DIR_NAME, true),
        (repository_name, true),
        (application_id, true),
    ] {
        current.push(component);
        ensure_owned_real_dir(
            &current,
            expected_uid,
            "app sandbox lock cards directory",
            strict_mode,
        )?;
    }
    debug_assert_eq!(
        current,
        session_home
            .join(LOCK_CARDS_HOST_RELATIVE)
            .join(LOCK_CARDS_BY_REPOSITORY_DIR_NAME)
            .join(repository_name)
            .join(application_id)
    );
    Ok(current)
}

#[derive(Default)]
struct LegacySeedBudget {
    files_copied: usize,
    bytes_copied: u64,
    limit_reached: bool,
}

fn is_owned_real_directory(path: &Path, expected_uid: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        !metadata.file_type().is_symlink() && metadata.is_dir() && metadata.uid() == expected_uid
    })
}

/// Folders currently being created and seeded by a launch worker; concurrent launches of the same
/// app wait on `SEEDING_FINISHED` until the first finishes filling the folder.
static SEEDING: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());
static SEEDING_FINISHED: std::sync::Condvar = std::sync::Condvar::new();

struct SeedingClaim(PathBuf);

impl SeedingClaim {
    fn wait_for(folder: PathBuf) -> Self {
        let mut seeding = SEEDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while seeding.contains(&folder) {
            seeding = SEEDING_FINISHED
                .wait(seeding)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        seeding.insert(folder.clone());
        Self(folder)
    }
}

impl Drop for SeedingClaim {
    fn drop(&mut self) {
        SEEDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
        SEEDING_FINISHED.notify_all();
    }
}

/// Whether `source` is one of SeedDesk's own folders, lies inside one or
/// contains one. Such a folder is never an app's earlier data, whatever the
/// app is called.
fn holds_seeddesk_state(session_home: &Path, source: &Path) -> bool {
    SEEDDESK_OWN_FOLDERS_RELATIVE
        .into_iter()
        .map(|relative| session_home.join(relative))
        .any(|state| source.starts_with(&state) || state.starts_with(source))
}

fn copy_legacy_regular_file(
    src_path: &Path,
    dst_path: &Path,
    expected_uid: u32,
    budget: &mut LegacySeedBudget,
) -> Result<()> {
    if budget.limit_reached {
        return Ok(());
    }
    if budget.files_copied >= MAX_LEGACY_SEED_FILES || budget.bytes_copied >= MAX_LEGACY_SEED_BYTES
    {
        budget.limit_reached = true;
        return Ok(());
    }
    if fs::symlink_metadata(dst_path).is_ok() {
        return Ok(());
    }
    let Ok(src_meta) = fs::symlink_metadata(src_path) else {
        return Ok(());
    };
    if src_meta.file_type().is_symlink() || !src_meta.is_file() || src_meta.uid() != expected_uid {
        return Ok(());
    }
    let Ok(src_file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(src_path)
    else {
        return Ok(());
    };
    let Ok(opened_meta) = src_file.metadata() else {
        return Ok(());
    };
    if !opened_meta.is_file() || opened_meta.uid() != expected_uid {
        return Ok(());
    }
    let remaining = MAX_LEGACY_SEED_BYTES.saturating_sub(budget.bytes_copied);
    if opened_meta.len() > remaining {
        budget.limit_reached = true;
        return Ok(());
    }
    let mut stage = seeddesk_atomic_file::Replacing::create_exact(dst_path)
        .with_context(|| format!("stage legacy seeded file {}", dst_path.display()))?;
    let mut limited = std::io::Read::take(src_file, remaining.saturating_add(1));
    let copied = io::copy(&mut limited, &mut stage)
        .with_context(|| format!("copy legacy file {}", src_path.display()))?;
    if copied > remaining {
        budget.limit_reached = true;
        return Ok(());
    }
    let owner_mode = opened_meta.mode() & 0o700;
    stage
        .file()
        .set_permissions(fs::Permissions::from_mode(owner_mode))
        .with_context(|| {
            format!(
                "preserve owner permissions on legacy seeded file {}",
                dst_path.display()
            )
        })?;
    match stage.commit_new() {
        Ok(()) => {
            budget.files_copied += 1;
            budget.bytes_copied = budget.bytes_copied.saturating_add(copied);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("commit legacy seeded file {}", dst_path.display()))
        }
    }
}

fn copy_legacy_directory_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    expected_uid: u32,
    depth: usize,
    budget: &mut LegacySeedBudget,
) -> Result<()> {
    if budget.limit_reached || depth > MAX_LEGACY_SEED_DEPTH {
        return Ok(());
    }
    let Ok(src_meta) = fs::symlink_metadata(src_dir) else {
        return Ok(());
    };
    if src_meta.file_type().is_symlink() || !src_meta.is_dir() || src_meta.uid() != expected_uid {
        return Ok(());
    }
    match fs::DirBuilder::new().mode(0o700).create(dst_dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !is_owned_real_directory(dst_dir, expected_uid) {
                return Ok(());
            }
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("create legacy seeded directory {}", dst_dir.display()));
        }
    }
    let Ok(entries) = fs::read_dir(src_dir) else {
        return Ok(());
    };
    for entry in entries {
        if budget.limit_reached {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let src_child = src_dir.join(&name);
        let dst_child = dst_dir.join(&name);
        let Ok(child_meta) = fs::symlink_metadata(&src_child) else {
            continue;
        };
        let file_type = child_meta.file_type();
        if file_type.is_symlink() || child_meta.uid() != expected_uid {
            continue;
        }
        if file_type.is_dir() {
            if depth < MAX_LEGACY_SEED_DEPTH {
                copy_legacy_directory_recursive(
                    &src_child,
                    &dst_child,
                    expected_uid,
                    depth + 1,
                    budget,
                )?;
            }
        } else if file_type.is_file() {
            copy_legacy_regular_file(&src_child, &dst_child, expected_uid, budget)?;
        }
    }
    let owner_mode = src_meta.mode() & 0o700;
    if owner_mode != 0o700 {
        let _ = fs::set_permissions(dst_dir, fs::Permissions::from_mode(owner_mode));
    }
    Ok(())
}

/// One-shot legacy `$HOME` seeder for newly created `RepositoryTrust::CoDev` sandbox homes; never
/// runs for `RepositoryTrust::External`, never reads SeedDesk state, and never modifies or deletes
/// host originals.
fn seed_codev_legacy_data_once(
    session_home: &Path,
    session_uid: u32,
    application_id: &str,
    app_data_dir: &Path,
) -> Result<()> {
    let prefixed = format!("seeddesk-{application_id}");
    let candidates: [(&[&str], &str); 6] = [
        (&[".local", "share"], application_id),
        (&[".local", "share"], prefixed.as_str()),
        (&[".local", "state"], application_id),
        (&[".local", "state"], prefixed.as_str()),
        (&[".config"], application_id),
        (&[".config"], prefixed.as_str()),
    ];

    let mut budget = LegacySeedBudget::default();
    for (parents, leaf) in candidates {
        if budget.limit_reached {
            break;
        }
        let mut src = session_home.to_path_buf();
        let mut valid_source = true;
        for segment in parents.iter().copied().chain(std::iter::once(leaf)) {
            src.push(segment);
            if !is_owned_real_directory(&src, session_uid) {
                valid_source = false;
                break;
            }
        }
        if !valid_source
            || app_data_dir.starts_with(&src)
            || holds_seeddesk_state(session_home, &src)
        {
            continue;
        }

        let mut dst = app_data_dir.to_path_buf();
        for segment in parents {
            dst.push(segment);
        }
        dst.push(leaf);
        if fs::symlink_metadata(&dst).is_ok() {
            continue;
        }

        let mut dst_parent = app_data_dir.to_path_buf();
        for segment in parents {
            dst_parent.push(segment);
            ensure_owned_real_dir(
                &dst_parent,
                session_uid,
                "sandbox legacy seed parent directory",
                false,
            )?;
        }

        copy_legacy_directory_recursive(&src, &dst, session_uid, 0, &mut budget)?;
    }

    if budget.limit_reached {
        warn!(
            event = "sandbox_codev_legacy_seed_bounded",
            application_id,
            files_copied = budget.files_copied,
            bytes_copied = budget.bytes_copied,
            "stopped CoDev legacy data seeding at safety bound"
        );
    }
    Ok(())
}

fn write_flatpak_info(path: &Path, sandbox_app_id: &str) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            !metadata.file_type().is_symlink() && metadata.is_file(),
            "flatpak-info path {} is not a regular file",
            path.display()
        );
        fs::remove_file(path)
            .with_context(|| format!("replace flatpak-info {}", path.display()))?;
    }
    let content = app_sandbox_launch::identity_text(sandbox_app_id);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o400)
        .open(path)
        .with_context(|| format!("create flatpak-info {}", path.display()))?;
    file.write_all(content.as_bytes())
        .with_context(|| format!("write flatpak-info {}", path.display()))?;
    Ok(())
}

fn path_is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated path string; `faccessat`
    // queries effective execute permission without mutating state.
    unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::X_OK,
            libc::AT_EACCESS,
        ) == 0
    }
}

fn ensure_bwrap_available() -> Result<()> {
    let bwrap = Path::new(BUBBLEWRAP_PATH);
    ensure!(
        path_is_executable_file(bwrap),
        "sandboxed application requires bubblewrap at {BUBBLEWRAP_PATH}, which is not available"
    );
    Ok(())
}

/// The user-namespace entry, when this host has it, which starts what
/// follows with the right to make user namespaces.
fn user_namespace_prefix(userns_exec: &Path) -> Vec<OsString> {
    if path_is_executable_file(userns_exec) {
        vec![userns_exec.as_os_str().to_owned()]
    } else {
        Vec::new()
    }
}

/// Starts Bubblewrap via the broker's app-home assembly (`run_app_home_assembly`), mounting
/// `mounts` below `home` first, wrapped in `userns_exec` when the host requires it.
fn bwrap_invocation_prefix(
    userns_exec: &Path,
    broker_executable: &Path,
    home: &Path,
    mounts: &[HomeMount],
) -> Vec<OsString> {
    let entries = mounts
        .iter()
        .map(|mount| home_assembly::AssemblyEntry {
            kind: if mount.folder {
                seeddesk_core::mount_assembly::Kind::Folder
            } else {
                seeddesk_core::mount_assembly::Kind::File
            },
            read_only: mount.read_only,
            source: mount.source.clone(),
            place: mount.place.clone(),
        })
        .collect::<Vec<_>>();
    let mut prefix = user_namespace_prefix(userns_exec);
    prefix.push(broker_executable.as_os_str().to_owned());
    prefix.push(OsString::from(APP_HOME_ASSEMBLY_ARGUMENT));
    prefix.extend(home_assembly::home_assembly_arguments(home, &entries));
    prefix.push(OsString::from(BUBBLEWRAP_PATH));
    prefix
}

pub(super) struct SandboxBuildContext<'a> {
    pub(super) broker_executable: &'a Path,
    pub(super) userns_exec: &'a Path,
    pub(super) sys_hidraw_dir: &'a Path,
    pub(super) dev_root: &'a Path,
    /// Whether the app home's mount points are prepared
    /// ([`prepare_home_mount_points`]); a test whose home does not exist
    /// leaves it alone.
    pub(super) prepare_home: bool,
}

impl<'a> SandboxBuildContext<'a> {
    fn host(broker_executable: &'a Path) -> Self {
        Self {
            broker_executable,
            userns_exec: Path::new(USER_NAMESPACE_EXEC),
            sys_hidraw_dir: Path::new("/sys/class/hidraw"),
            dev_root: Path::new("/dev"),
            prepare_home: true,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The program a test runs in the broker executable's place inside the
    /// sandboxes it builds on this thread.
    pub(super) static TEST_BROKER_EXECUTABLE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Wrap an already-validated application launch command for Bubblewrap
/// confinement while keeping `session-bus-holder` unconfined in the outer
/// mount namespace.
pub(super) fn wrap_command_for_sandbox(
    application: &ActiveApplication,
    session: &ApplicationSession,
    placement: &LaunchSurroundings<'_>,
    parameters: &BTreeMap<String, Vec<u8>>,
    prepared: &PreparedAppSandbox,
    program: &Path,
    argv: &[OsString],
) -> Result<(PathBuf, Vec<OsString>)> {
    let broker_executable = std::env::current_exe()
        .context("resolve broker executable path for sandbox egress launcher")?;
    #[cfg(test)]
    let broker_executable = TEST_BROKER_EXECUTABLE
        .with(|test| test.borrow().clone())
        .unwrap_or(broker_executable);
    let context = SandboxBuildContext::host(&broker_executable);
    wrap_command_for_sandbox_with_context(
        application,
        session,
        placement,
        parameters,
        prepared,
        program,
        argv,
        &context,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_command_for_sandbox_with_context(
    application: &ActiveApplication,
    session: &ApplicationSession,
    placement: &LaunchSurroundings<'_>,
    parameters: &BTreeMap<String, Vec<u8>>,
    prepared: &PreparedAppSandbox,
    program: &Path,
    argv: &[OsString],
    context: &SandboxBuildContext<'_>,
) -> Result<(PathBuf, Vec<OsString>)> {
    ensure_bwrap_available()?;

    let capabilities = &prepared.metadata.capabilities;
    let (has_holder, holder_prefix, inner_program_and_args) = if application.spec.launcher.is_some()
    {
        let separator = argv
            .iter()
            .position(|arg| arg == "--")
            .context("sandboxed launcher argv is missing '--' separator")?;
        let inner = argv
            .get(separator + 1..)
            .filter(|tail| !tail.is_empty())
            .context("sandboxed launcher argv is missing application program after '--'")?;
        (true, &argv[..separator], inner.to_vec())
    } else {
        let mut inner = Vec::with_capacity(argv.len() + 1);
        inner.push(program.as_os_str().to_owned());
        inner.extend(argv.iter().cloned());
        (false, &[][..], inner)
    };

    // Only the holder can connect a sandbox's network before its program runs.
    ensure!(
        has_holder || !matches!(capabilities.network, NetworkCapability::Internet),
        "an application with internet access must be started through its launcher"
    );

    let mut bwrap_args = build_bwrap_arguments(
        application,
        session,
        placement,
        parameters,
        prepared,
        &inner_program_and_args,
        has_holder,
        context,
    )?;
    if context.prepare_home {
        prepare_home_mount_points(&bwrap_args, &session.home).map_err(|error| {
            match error.downcast_ref::<UnusableMountPoint>() {
                Some(unusable) => {
                    anyhow!(unusable.refusal(&prepared.metadata.application_id, &session.home))
                }
                None => error,
            }
        })?;
    }

    // Bubblewrap binds only the home; every bind below it is mounted by the
    // assembly first, onto the places just prepared.
    let home_mounts;
    (bwrap_args, home_mounts) = take_home_mounts(bwrap_args, &session.home)?;
    let prefix = bwrap_invocation_prefix(
        context.userns_exec,
        context.broker_executable,
        &prepared.app_data_dir,
        &home_mounts,
    );

    if has_holder {
        let mut rewritten =
            Vec::with_capacity(holder_prefix.len() + prefix.len() + bwrap_args.len() + 4);
        let mut saw_deny_keyring = false;
        for arg in holder_prefix {
            // The launch's own bus places, the cooperation route and the
            // sandbox options are this rewrite's alone.
            if arg.to_str().is_some_and(|s| {
                s.starts_with(SOCKET_DIRECTORY_ARGUMENT_PREFIX)
                    || s.starts_with(COOPERATION_REGISTRY_ARGUMENT_PREFIX)
                    || s.starts_with(APP_SANDBOX_ARGUMENT_PREFIX)
                    || s == SANDBOX_INTERNET_ARGUMENT
                    || s == COOPERATION_DISABLED_ARGUMENT
                    || s == REQUIRE_BUS_REGISTRATION_ARGUMENT
            }) {
                continue;
            }
            if arg == DENY_KEYRING_ARGUMENT {
                saw_deny_keyring = true;
            }
            rewritten.push(arg.clone());
        }
        let mut socket_dir_arg = OsString::from(SOCKET_DIRECTORY_ARGUMENT_PREFIX);
        socket_dir_arg.push(prepared.bus_directory.as_os_str());
        rewritten.push(socket_dir_arg);
        let mut sandbox_arg = OsString::from(APP_SANDBOX_ARGUMENT_PREFIX);
        sandbox_arg.push(prepared.private_directory.as_os_str());
        rewritten.push(sandbox_arg);
        // Disable application cooperation so host apps aren't advertised on the sandbox bus and
        // host requests aren't routed into it, while still requiring bus registration for document
        // mediation.
        rewritten.push(OsString::from(COOPERATION_DISABLED_ARGUMENT));
        rewritten.push(OsString::from(REQUIRE_BUS_REGISTRATION_ARGUMENT));
        if matches!(capabilities.network, NetworkCapability::Internet) {
            rewritten.push(OsString::from(SANDBOX_INTERNET_ARGUMENT));
        }
        if !capabilities.keyring && !saw_deny_keyring {
            rewritten.push(OsString::from(DENY_KEYRING_ARGUMENT));
        }
        rewritten.push(OsString::from("--"));
        rewritten.extend(prefix);
        rewritten.extend(bwrap_args);
        Ok((program.to_path_buf(), rewritten))
    } else {
        let bwrap_program = PathBuf::from(&prefix[0]);
        let mut wrapped_argv = Vec::with_capacity(prefix.len() + bwrap_args.len());
        wrapped_argv.extend(prefix.into_iter().skip(1));
        wrapped_argv.extend(bwrap_args);
        Ok((bwrap_program, wrapped_argv))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_bwrap_arguments(
    application: &ActiveApplication,
    session: &ApplicationSession,
    placement: &LaunchSurroundings<'_>,
    parameters: &BTreeMap<String, Vec<u8>>,
    prepared: &PreparedAppSandbox,
    inner_program_and_args: &[OsString],
    holder_records_sandbox: bool,
    context: &SandboxBuildContext<'_>,
) -> Result<Vec<OsString>> {
    let capabilities = &prepared.metadata.capabilities;
    let mut args = Vec::<OsString>::with_capacity(128);
    let push = |args: &mut Vec<OsString>, s: &str| args.push(OsString::from(s));
    let push_path = |args: &mut Vec<OsString>, p: &Path| args.push(p.as_os_str().to_owned());
    // Every other bind's source, for the opened path's own check (step 14).
    let mut bound = Vec::<PathBuf>::new();
    let bind = |args: &mut Vec<OsString>,
                bound: &mut Vec<PathBuf>,
                flag: &str,
                source: &Path,
                destination: &Path| {
        bound.push(source.to_owned());
        args.extend([
            OsString::from(flag),
            source.as_os_str().to_owned(),
            destination.as_os_str().to_owned(),
        ]);
    };

    // 0. The holder learns the sandbox's first process and records it in the
    // launch's private folder before releasing the program, so the services
    // on its bus read the program's file view from there.
    if holder_records_sandbox {
        for (flag, slot) in [
            ("--info-fd", Slot::BWRAP_INFO),
            ("--block-fd", Slot::BWRAP_BLOCK),
        ] {
            push(&mut args, flag);
            push(&mut args, &slot.number().to_string());
        }
    }

    // 1. Namespaces, process death safety, system-call filter, and capability drop.
    // Keep nested user namespaces allowed (no `--disable-userns`): repository
    // apps start the shared tool sandbox (`seeddesk_tool_sandbox::ToolSandbox`,
    // including `query_mime_type` in `seeddesk-app-services`) inside the app
    // sandbox, which needs a user namespace.
    for flag in [
        "--die-with-parent",
        "--new-session",
        "--unshare-user",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-ipc",
        "--cap-drop",
        "ALL",
    ] {
        push(&mut args, flag);
    }
    push(&mut args, "--add-seccomp-fd");
    push(&mut args, &Slot::BWRAP_SECCOMP.number().to_string());
    // Every sandbox has a network of its own, so this computer's loopback
    // services and abstract sockets are out of its reach. One with internet
    // access is connected to the network by the holder before its program
    // runs (`SANDBOX_INTERNET_ARGUMENT`).
    push(&mut args, "--unshare-net");

    for flag in [
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/run",
    ] {
        push(&mut args, flag);
    }

    bind(
        &mut args,
        &mut bound,
        "--ro-bind",
        Path::new("/usr"),
        Path::new("/usr"),
    );
    for path in SYSTEM_ALIASES {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            let target =
                fs::read_link(path).with_context(|| format!("read system alias symlink {path}"))?;
            push(&mut args, "--symlink");
            push_path(&mut args, &target);
            push(&mut args, path);
        } else if metadata.is_dir() {
            bind(
                &mut args,
                &mut bound,
                "--ro-bind",
                Path::new(path),
                Path::new(path),
            );
        }
    }
    for path in READ_ONLY_ETC_AND_CACHE {
        bind(
            &mut args,
            &mut bound,
            "--ro-bind-try",
            Path::new(path),
            Path::new(path),
        );
    }

    // 4. Name resolution only for internet access, through the sandbox's own
    // nameserver, which its network connection forwards to this computer's
    // resolver.
    if let Some(resolver) = &prepared.resolver {
        bind(
            &mut args,
            &mut bound,
            "--ro-bind",
            resolver,
            Path::new("/etc/resolv.conf"),
        );
        bind(
            &mut args,
            &mut bound,
            "--ro-bind-try",
            Path::new("/etc/hosts"),
            Path::new("/etc/hosts"),
        );
    }

    // Bind private RW app home at `session.home` (hiding host `$HOME`) BEFORE
    // executable/font/broker RO overlays so account-mode paths under
    // `<session.home>/.local/share/seeddesk/...` overlay cleanly instead of being covered.
    bind(
        &mut args,
        &mut bound,
        "--bind",
        &prepared.app_data_dir,
        &session.home,
    );
    for relative in READ_ONLY_HOME_OVERLAYS {
        let host_path = session.home.join(relative);
        if host_path.exists() {
            bind(
                &mut args,
                &mut bound,
                "--ro-bind-try",
                &host_path,
                &host_path,
            );
        }
    }

    bind_readonly_executable(&mut args, &application.executable);
    bound.push(application.executable.clone());
    if matches!(capabilities.network, NetworkCapability::Domains { .. })
        || prepared.open_path.is_some()
    {
        bind_readonly_executable(&mut args, context.broker_executable);
        bound.push(context.broker_executable.to_owned());
    }
    let font_dir = session
        .layout
        .resolve(crate::locations::ARTIFACT_DIRECTORY)
        .join(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY);
    if font_dir.is_dir() {
        bind(&mut args, &mut bound, "--ro-bind-try", &font_dir, &font_dir);
    }

    // 7. Strictly selective /run sockets.
    // Never mount /run/user/{uid} or /run/user/{uid}/seeddesk wholesale, and
    // never expose generation-control.sock or /run/user/{uid}/seeddesk/bus/.
    let login_runtime_dir = session.login_runtime_directory();
    let user_seeddesk_dir = login_runtime_dir.join("seeddesk");
    push(&mut args, "--perms");
    push(&mut args, "0700");
    push(&mut args, "--dir");
    push_path(&mut args, &login_runtime_dir);
    push(&mut args, "--perms");
    push(&mut args, "0700");
    push(&mut args, "--dir");
    push_path(&mut args, &user_seeddesk_dir);

    // Bind per-app `xdg-document-portal` FUSE view (`doc/by-app/<app_id>`) onto both
    // `<launch_runtime>/doc` and `/run/flatpak/doc` so per-app R/W grants are enforced without
    // exposing the unfiltered host FUSE root.
    bind(
        &mut args,
        &mut bound,
        "--bind",
        placement.runtime_directory,
        placement.runtime_directory,
    );
    let doc_dir = placement.runtime_directory.join("doc");
    let doc_by_app_dir = prepared
        .daemon_runtime
        .join("doc")
        .join("by-app")
        .join(&prepared.app_id);
    bind(
        &mut args,
        &mut bound,
        "--bind-try",
        &doc_by_app_dir,
        &doc_dir,
    );
    bind(
        &mut args,
        &mut bound,
        "--bind-try",
        &doc_by_app_dir,
        Path::new(FLATPAK_DOC_SANDBOX_PATH),
    );

    // Never bind host account sockets directly (they only check UID, which the sandbox shares);
    // desktop services go through the bus proxy and audio through the launch's sound filter at the
    // Pulse socket path.
    if let Some(sound) = &prepared.sound_socket {
        let pulse_dir = login_runtime_dir.join(SANDBOX_PULSE_DIRECTORY);
        push(&mut args, "--perms");
        push(&mut args, "0700");
        push(&mut args, "--dir");
        push_path(&mut args, &pulse_dir);
        bind(
            &mut args,
            &mut bound,
            "--bind",
            sound,
            &pulse_dir.join(SANDBOX_PULSE_SOCKET),
        );
    }

    // 8. The graphics cards, every vendor's, exactly as the launch's X server
    // gets them: device nodes, driver registration and sysfs topology.
    let gpu = gpu_bind_arguments(context.dev_root);
    bound.extend(
        gpu.as_chunks::<3>()
            .0
            .iter()
            .map(|bind| PathBuf::from(&bind[1])),
    );
    args.extend(gpu);

    // 9. MIDI capability: zero /dev/snd devices unless declared.
    if capabilities.midi {
        let snd_dir = context.dev_root.join("snd");
        let seq = snd_dir.join("seq");
        bind(&mut args, &mut bound, "--dev-bind-try", &seq, &seq);
        for midi_node in matching_midi_nodes(&snd_dir) {
            bind(&mut args, &mut bound, "--dev-bind", &midi_node, &midi_node);
        }
    }

    if !capabilities.hid.is_empty() {
        for hid_node in matching_hidraw_nodes(
            context.sys_hidraw_dir,
            context.dev_root,
            &capabilities.hid,
            &prepared.granted_hid_nodes,
        ) {
            bind(&mut args, &mut bound, "--dev-bind", &hid_node, &hid_node);
        }
        bind(
            &mut args,
            &mut bound,
            "--ro-bind-try",
            context.sys_hidraw_dir,
            Path::new("/sys/class/hidraw"),
        );
    }

    if capabilities.mutator_attention {
        let mutator_events = session.home.join(MUTATOR_EVENTS_RELATIVE);
        bind(
            &mut args,
            &mut bound,
            "--ro-bind-try",
            &mutator_events,
            &mutator_events,
        );
        push(&mut args, "--setenv");
        push(&mut args, ATTENTION_SUBSCRIPTIONS_ENV);
        push(&mut args, "1");
    } else {
        push(&mut args, "--unsetenv");
        push(&mut args, ATTENTION_SUBSCRIPTIONS_ENV);
    }

    // 12. App IPC capability: mount only declared channels RW at both
    // $HOME/.local/state/<channel> and <launch_runtime>/seeddesk-app-ipc/<channel>.
    for mount in &prepared.app_ipc_mounts {
        bind(
            &mut args,
            &mut bound,
            "--bind",
            &mount.host_dir,
            &mount.home_state_dest,
        );
        bind(
            &mut args,
            &mut bound,
            "--bind",
            &mount.host_dir,
            &mount.runtime_dest,
        );
    }
    if let Some(ipc_root) = &prepared.app_ipc_runtime_root {
        push(&mut args, "--setenv");
        push(&mut args, APP_IPC_ENV);
        push_path(&mut args, ipc_root);
    } else {
        push(&mut args, "--unsetenv");
        push(&mut args, APP_IPC_ENV);
    }

    // 12b. Mount per-app `by-repository/<repository>/<app_id>` dirs at
    // `$HOME/.local/state/seeddesk/warnings` and `seeddesk-lock-cards` after `<session.home>` and
    // `app_ipc` so apps stay isolated.
    let warnings_dest = session.home.join(WARNINGS_HOST_RELATIVE);
    bind(
        &mut args,
        &mut bound,
        "--bind",
        &prepared.warnings_dir,
        &warnings_dest,
    );
    // The app reads its dismissals where every app does, from a folder of
    // the desktop's own that only the desktop writes.
    bind(
        &mut args,
        &mut bound,
        "--ro-bind",
        &prepared.dismissals_dir,
        &warnings_dest.join(WARNINGS_DISMISSED_DIR_NAME),
    );

    let lock_cards_dest = session.home.join(LOCK_CARDS_HOST_RELATIVE);
    bind(
        &mut args,
        &mut bound,
        "--bind",
        &prepared.lock_cards_dir,
        &lock_cards_dest,
    );

    // 13. Flatpak identity for portal_documents classification, from the
    // launch's private folder, which nothing inside can write.
    bind(
        &mut args,
        &mut bound,
        "--ro-bind",
        &prepared.flatpak_info,
        Path::new(FLATPAK_INFO_SANDBOX_PATH),
    );

    // 14. Human-granted open_path bind after private home bind so siblings stay invisible. The
    //     broker-walked object is bound at the opened path and must be the source of no other bind.
    let opened_on = parameters
        .get(REPOSITORY_APP_OPEN_PATH_PARAMETER)
        .or_else(|| parameters.get("open_path"));
    match (&prepared.open_path, opened_on) {
        (Some(target), Some(raw)) => {
            ensure!(
                target.requested.as_os_str().as_bytes() == raw.as_slice(),
                "the sandbox was prepared for another open_path target"
            );
            open_path_target::refuse_object_bound_elsewhere(&bound, target)?;
            push(
                &mut args,
                if target.writable {
                    "--bind"
                } else {
                    "--ro-bind"
                },
            );
            push_path(&mut args, &target.walked);
            push_path(&mut args, &target.requested);
        }
        (None, None) => {}
        _ => bail!("the sandbox was prepared for another open_path target"),
    }

    // 15. Strip host-only credentials and the broker's endpoints, which the
    // holder keeps for the services its bus starts, and set the sandbox's
    // working directory.
    for name in ["SSH_AUTH_SOCK"]
        .into_iter()
        .chain(WITHHELD_BROKER_ENDPOINTS)
    {
        push(&mut args, "--unsetenv");
        push(&mut args, name);
    }
    push(&mut args, "--chdir");
    push_path(&mut args, &session.home);

    // 16. End bwrap flags and emit inner command. A launch opened on a file
    // or folder first checks, inside, that the object mounted there is the
    // one the broker found, then becomes the rest of the command.
    push(&mut args, "--");
    if let Some(target) = &prepared.open_path {
        args.extend(open_path_target::open_path_check_prefix(
            context.broker_executable,
            target,
        ));
    }
    if let Some(egress_socket) = &prepared.egress_socket {
        push_path(&mut args, context.broker_executable);
        push(&mut args, APP_EGRESS_LAUNCHER_ARGUMENT);
        push(&mut args, "--socket");
        push_path(&mut args, egress_socket);
        push(&mut args, "--");
    }
    args.extend(inner_program_and_args.iter().cloned());
    Ok(args)
}

/// An entry of a folder the app can write that stands where SeedDesk places
/// something of its own.
#[derive(Debug)]
struct UnusableMountPoint {
    /// What stands there: "link", "file" or "folder".
    found: &'static str,
    /// Where it stands, inside the app's home.
    inside: PathBuf,
    /// The folder on this computer that holds it.
    folder: PathBuf,
}

impl UnusableMountPoint {
    fn refusal(&self, application: &str, session_home: &Path) -> String {
        let folder = match self.folder.strip_prefix(session_home) {
            Ok(relative) => format!("~/{}", relative.display()),
            Err(_) => self.folder.display().to_string(),
        };
        format!(
            "{application} was not started: its data folder holds a {found} where SeedDesk places its own folders ({inside}). Remove the {found} from {folder} to start it again.",
            found = self.found,
            inside = self.inside.display(),
        )
    }
}

impl std::fmt::Display for UnusableMountPoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "a {} stands at the sandbox mount point {} in {}",
            self.found,
            self.inside.display(),
            self.folder.display()
        )
    }
}

impl std::error::Error for UnusableMountPoint {}

enum BwrapOption {
    /// Options with this many values and no place in the file view.
    Values(usize),
    /// Something other than a bind made at the option's last value, of this
    /// many values.
    Made(usize),
    Bind {
        writable: bool,
        optional: bool,
    },
}

/// Every option [`build_bwrap_arguments`] emits, and the descriptor binds.
fn bwrap_option(option: &OsStr) -> Option<BwrapOption> {
    let bind = |writable, optional| BwrapOption::Bind { writable, optional };
    Some(match option.to_str()? {
        "--die-with-parent" | "--new-session" | "--unshare-user" | "--unshare-pid"
        | "--unshare-uts" | "--unshare-ipc" | "--unshare-net" => BwrapOption::Values(0),
        "--info-fd" | "--block-fd" | "--add-seccomp-fd" | "--cap-drop" | "--perms"
        | "--unsetenv" | "--chdir" => BwrapOption::Values(1),
        "--setenv" => BwrapOption::Values(2),
        "--proc" | "--dev" | "--tmpfs" | "--dir" => BwrapOption::Made(1),
        // A descriptor's object is not known here, so none is mounted below
        // the home.
        "--symlink" | "--bind-fd" | "--ro-bind-fd" => BwrapOption::Made(2),
        "--ro-bind" => bind(false, false),
        "--ro-bind-try" => bind(false, true),
        "--bind" | "--dev-bind" => bind(true, false),
        "--bind-try" | "--dev-bind-try" => bind(true, true),
        _ => return None,
    })
}

/// A bind below the app's home, which the app-home assembly mounts before
/// Bubblewrap runs ([`take_home_mounts`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HomeMount {
    pub(super) source: PathBuf,
    /// Where it is seen, relative to the home.
    pub(super) place: PathBuf,
    pub(super) folder: bool,
    pub(super) read_only: bool,
    /// Given as a `-try` bind, which Bubblewrap leaves out when its source
    /// is missing.
    pub(super) optional: bool,
}

/// Splits binds strictly below `session_home` out of bwrap args because shared app homes can change
/// before bwrap 0.9.0 looks them up (following links/creating targets). `run_app_home_assembly`
/// mounts them onto held-open places instead.
fn take_home_mounts(
    bwrap_args: Vec<OsString>,
    session_home: &Path,
) -> Result<(Vec<OsString>, Vec<HomeMount>)> {
    let mut kept = Vec::with_capacity(bwrap_args.len());
    let mut mounts = Vec::new();
    let mut remaining = bwrap_args.into_iter();
    while let Some(option) = remaining.next() {
        if option == "--" {
            kept.push(option);
            kept.extend(remaining);
            break;
        }
        let kind = bwrap_option(&option).with_context(|| {
            format!(
                "the sandbox's binds cannot be read: unknown option {}",
                option.display()
            )
        })?;
        let count = match kind {
            BwrapOption::Values(count) | BwrapOption::Made(count) => count,
            BwrapOption::Bind { .. } => 2,
        };
        let values = remaining.by_ref().take(count).collect::<Vec<_>>();
        ensure!(
            values.len() == count,
            "the sandbox's option {} is incomplete",
            option.display()
        );
        let BwrapOption::Bind { writable, optional } = kind else {
            kept.push(option);
            kept.extend(values);
            continue;
        };
        let (source, destination) = (Path::new(&values[0]), Path::new(&values[1]));
        let Some(place) = destination
            .strip_prefix(session_home)
            .ok()
            .filter(|place| !place.as_os_str().is_empty())
        else {
            kept.push(option);
            kept.extend(values);
            continue;
        };
        let folder = match fs::metadata(source) {
            Ok(metadata) => metadata.is_dir(),
            // Bubblewrap leaves out an optional bind of nothing, too.
            Err(error) if optional && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect sandbox mount source {}", source.display()))
            }
        };
        mounts.push(HomeMount {
            source: source.to_owned(),
            place: place.to_owned(),
            folder,
            read_only: !writable,
            optional,
        });
    }
    Ok((kept, mounts))
}

/// A folder of the host seen at or below the sandbox's home.
struct HomeLayer {
    destination: PathBuf,
    source: PathBuf,
    writable: bool,
}

/// Pre-creates home mount points component-by-component without following links (0700 dirs, 0444
/// empty files, matching bwrap) so bwrap creates nothing inside the writable home. Unusable entries
/// refuse launch (`UnusableMountPoint`).
fn prepare_home_mount_points(bwrap_args: &[OsString], session_home: &Path) -> Result<()> {
    let mut layers = Vec::<HomeLayer>::new();
    let mut remaining = bwrap_args;
    while let Some((option, values)) = remaining.split_first() {
        if option == "--" {
            break;
        }
        let kind = bwrap_option(option).with_context(|| {
            format!(
                "the sandbox's mount points cannot be prepared: unknown option {}",
                option.display()
            )
        })?;
        let count = match kind {
            BwrapOption::Values(count) | BwrapOption::Made(count) => count,
            BwrapOption::Bind { .. } => 2,
        };
        ensure!(
            values.len() >= count,
            "the sandbox's option {} is incomplete",
            option.display()
        );
        let (values, rest) = values.split_at(count);
        remaining = rest;
        let below_home = |destination: &Path| {
            destination != session_home && destination.starts_with(session_home)
        };
        let (writable, optional) = match kind {
            BwrapOption::Values(_) => continue,
            BwrapOption::Made(_) => {
                ensure!(
                    !below_home(Path::new(&values[count - 1])),
                    "the sandbox's option {} makes {} inside the app's home",
                    option.display(),
                    Path::new(&values[count - 1]).display()
                );
                continue;
            }
            BwrapOption::Bind { writable, optional } => (writable, optional),
        };
        let (source, destination) = (Path::new(&values[0]), Path::new(&values[1]));
        if !destination.starts_with(session_home) {
            continue;
        }
        let directory = match fs::metadata(source) {
            Ok(metadata) => metadata.is_dir(),
            // Bubblewrap leaves out an optional bind of nothing, too.
            Err(error) if optional && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect sandbox mount source {}", source.display()))
            }
        };
        if below_home(destination) {
            let layer = layers
                .iter()
                .filter(|layer| {
                    destination != layer.destination && destination.starts_with(&layer.destination)
                })
                // The innermost; the later of two at one place.
                .max_by_key(|layer| layer.destination.components().count())
                .with_context(|| {
                    format!(
                        "sandbox mount point {} has no app home below it",
                        destination.display()
                    )
                })?;
            if layer.writable {
                prepare_mount_point(layer, destination, session_home, directory)?;
            }
        }
        if directory {
            layers.push(HomeLayer {
                destination: destination.to_owned(),
                source: source.to_owned(),
                writable,
            });
        }
    }
    Ok(())
}

fn prepare_mount_point(
    layer: &HomeLayer,
    destination: &Path,
    session_home: &Path,
    directory: bool,
) -> Result<()> {
    use rustix::{
        fs::{fchmod, fstat, mkdirat, open, openat, statat, AtFlags, FileType, Mode, OFlags},
        io::Errno,
    };
    const FOLDER: OFlags = OFlags::PATH
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    let mut at = open(&layer.source, FOLDER, Mode::empty())
        .with_context(|| format!("open sandbox folder {}", layer.source.display()))?;
    let relative = destination
        .strip_prefix(&layer.destination)
        .context("a sandbox mount point left its folder")?;
    let mut names = relative.components().peekable();
    let mut inside = layer
        .destination
        .strip_prefix(session_home)
        .unwrap_or(Path::new(""))
        .to_owned();
    while let Some(component) = names.next() {
        let std::path::Component::Normal(name) = component else {
            bail!(
                "sandbox mount point {} is not a plain path",
                destination.display()
            );
        };
        inside.push(name);
        let failed = |error: Errno| {
            anyhow::Error::from(error)
                .context(format!("prepare sandbox mount point {}", inside.display()))
        };
        let unusable = |found| UnusableMountPoint {
            found,
            inside: inside.clone(),
            folder: layer.source.clone(),
        };
        if names.peek().is_none() && !directory {
            match openat(
                &at,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o444),
            ) {
                // Whatever the broker's own creation mask is.
                Ok(file) => fchmod(&file, Mode::from_raw_mode(0o444)).map_err(failed)?,
                Err(Errno::EXIST) => {
                    let entry = openat(
                        &at,
                        name,
                        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(failed)?;
                    match FileType::from_raw_mode(fstat(&entry).map_err(failed)?.st_mode) {
                        FileType::RegularFile => {}
                        FileType::Symlink => bail!(unusable("link")),
                        FileType::Directory => bail!(unusable("folder")),
                        _ => bail!(unusable("file")),
                    }
                }
                Err(error) => return Err(failed(error)),
            }
            return Ok(());
        }
        let opened = match openat(&at, name, FOLDER, Mode::empty()) {
            Err(Errno::NOENT) => {
                match mkdirat(&at, name, Mode::from_raw_mode(0o700)) {
                    // Another launch of the same app may be making it too.
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(failed(error)),
                }
                openat(&at, name, FOLDER, Mode::empty())
            }
            opened => opened,
        };
        at = match opened {
            Ok(folder) => folder,
            Err(Errno::NOTDIR | Errno::LOOP) => {
                let link = statat(&at, name, AtFlags::SYMLINK_NOFOLLOW)
                    .is_ok_and(|entry| FileType::from_raw_mode(entry.st_mode) == FileType::Symlink);
                bail!(unusable(if link { "link" } else { "file" }))
            }
            Err(error) => return Err(failed(error)),
        };
    }
    Ok(())
}

fn bind_readonly_executable(args: &mut Vec<OsString>, executable: &Path) {
    // `/usr` and system aliases (`/bin`, `/lib`, `/lib64`, `/sbin`) are already RO in step 3;
    // re-binding under them fails on bwrap >= 0.10 when the executable is a symlink (e.g.
    // `/usr/bin/sh` or `/usr/bin/python3` on Fedora).
    if executable.starts_with("/usr")
        || SYSTEM_ALIASES
            .iter()
            .any(|alias| executable.starts_with(alias))
    {
        return;
    }
    args.push(OsString::from("--ro-bind"));
    args.push(executable.as_os_str().to_owned());
    args.push(executable.as_os_str().to_owned());
}

fn matching_midi_nodes(snd_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(snd_dir) else {
        return Vec::new();
    };
    let mut nodes: Vec<PathBuf> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            if !name.as_bytes().starts_with(b"midi") {
                return None;
            }
            let path = snd_dir.join(name);
            let metadata = fs::symlink_metadata(&path).ok()?;
            (!metadata.file_type().is_symlink() && metadata.file_type().is_char_device())
                .then_some(path)
        })
        .collect();
    nodes.sort();
    nodes
}

pub(super) const HOST_HIDRAW_CLASS_DIRECTORY: &str = "/sys/class/hidraw";
pub(super) const HOST_DEVICE_DIRECTORY: &str = "/dev";

/// Detects if declared HID nodes changed since launch (plug/unplug, renumbering, or post-launch
/// grant). Because the sandbox `/dev` is static, a background half must restart to see changes.
pub(super) fn hid_nodes_changed(running: &RunningSandbox, now: &[PathBuf]) -> bool {
    !running.hid_devices.is_empty() && running.hid_nodes.as_slice() != now
}

pub(super) fn current_hid_nodes(
    running: &RunningSandbox,
    granted: &BTreeSet<hardware_state::hid::HidNodeIdentity>,
) -> Vec<PathBuf> {
    let declared: Vec<HidDeviceCapability> = running
        .hid_devices
        .iter()
        .map(|device| HidDeviceCapability {
            vendor: device.vendor,
            product: device.product,
        })
        .collect();
    matching_hidraw_nodes(
        Path::new(HOST_HIDRAW_CLASS_DIRECTORY),
        Path::new(HOST_DEVICE_DIRECTORY),
        &declared,
        granted,
    )
}

/// Enumerates `/dev/hidrawN` matching `declared` (via `device/uevent`) and `granted` by the root
/// service. Nodes shared with keyboards/security keys or without the service are never bound.
pub(super) fn matching_hidraw_nodes(
    sys_hidraw_dir: &Path,
    dev_root: &Path,
    declared: &[HidDeviceCapability],
    granted: &BTreeSet<hardware_state::hid::HidNodeIdentity>,
) -> Vec<PathBuf> {
    if declared.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(sys_hidraw_dir) else {
        return Vec::new();
    };
    let mut nodes: Vec<PathBuf> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            if !name.as_bytes().starts_with(b"hidraw") {
                return None;
            }
            let uevent = fs::read_to_string(entry.path().join("device/uevent")).ok()?;
            let parsed = SessionHidDevice::from_uevent(&uevent)?;
            let matched = declared
                .iter()
                .any(|cap| cap.vendor == parsed.vendor && cap.product == parsed.product);
            if !matched {
                return None;
            }
            let dev_node = dev_root.join(name);
            let metadata = fs::symlink_metadata(&dev_node).ok()?;
            granted_hidraw_node(&metadata, granted).then_some(dev_node)
        })
        .collect();
    nodes.sort();
    nodes
}

fn granted_hidraw_node(
    metadata: &fs::Metadata,
    granted: &BTreeSet<hardware_state::hid::HidNodeIdentity>,
) -> bool {
    !metadata.file_type().is_symlink()
        && metadata.file_type().is_char_device()
        && granted.contains(&hardware_state::hid::HidNodeIdentity::of(metadata))
}

fn is_forbidden_open_path(path: &Path, session_home: &Path) -> bool {
    if path == Path::new("/") || path == session_home {
        return true;
    }
    const RESERVED_ROOTS: [&str; 12] = [
        "/proc",
        "/dev",
        "/sys",
        "/run",
        "/etc",
        "/usr",
        "/bin",
        "/lib",
        "/lib64",
        "/sbin",
        "/tmp",
        FLATPAK_INFO_SANDBOX_PATH,
    ];
    if RESERVED_ROOTS
        .iter()
        .any(|reserved| path == Path::new(reserved))
    {
        return true;
    }
    if path.starts_with("/proc") || path.starts_with("/sys") || path.starts_with("/dev") {
        return true;
    }
    // Never expose SeedDesk runtime control/bus sockets via open_path.
    if path.starts_with("/run/user") && path.to_string_lossy().contains("seeddesk") {
        return true;
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppEgressLauncherArgs {
    pub(crate) socket: PathBuf,
    pub(crate) program: OsString,
    pub(crate) args: Vec<OsString>,
}

/// Parse arguments after `--seeddesk-app-egress-launcher`:
/// `--socket <unix_socket_path> -- <program> [args...]`.
pub(crate) fn parse_app_egress_launcher_args(
    arguments: &[OsString],
) -> Result<AppEgressLauncherArgs> {
    let separator = arguments
        .iter()
        .position(|arg| arg == "--")
        .context("missing '--' separator for --seeddesk-app-egress-launcher")?;
    let options = &arguments[..separator];
    let tail = &arguments[separator + 1..];
    ensure!(
        !tail.is_empty() && !tail[0].is_empty(),
        "missing program after '--' for --seeddesk-app-egress-launcher"
    );
    let mut socket: Option<PathBuf> = None;
    let mut index = 0;
    while index < options.len() {
        let option = &options[index];
        if option == "--socket" {
            let value = options
                .get(index + 1)
                .filter(|value| !value.is_empty())
                .context("missing socket path after --socket")?;
            ensure!(
                socket.replace(PathBuf::from(value)).is_none(),
                "--socket option may only be supplied once"
            );
            index += 2;
            continue;
        }
        bail!(
            "unexpected option {:?} for --seeddesk-app-egress-launcher",
            option
        );
    }
    let socket = socket.context("missing required --socket <unix_socket_path>")?;
    Ok(AppEgressLauncherArgs {
        socket,
        program: tail[0].clone(),
        args: tail[1..].to_vec(),
    })
}

static EGRESS_LAUNCHER_SIGNAL_PIPE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn egress_launcher_signal_handler(sig: libc::c_int) {
    let fd = EGRESS_LAUNCHER_SIGNAL_PIPE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [sig as u8];
        // SAFETY: `write` is async-signal-safe and `byte` points to 1 valid byte.
        let _ = unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
    }
}

struct EgressSignalForwarder {
    read_fd: OwnedFd,
    _write_fd: OwnedFd,
    prev_term: libc::sigaction,
    prev_int: libc::sigaction,
}

impl EgressSignalForwarder {
    fn install() -> io::Result<Self> {
        let mut fds = [-1_i32; 2];
        // SAFETY: `fds` points to 2 writable `c_int` slots.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` returned two newly opened file descriptors owned here.
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        EGRESS_LAUNCHER_SIGNAL_PIPE_FD.store(write_fd.as_raw_fd(), Ordering::SeqCst);

        // SAFETY: zero-initializing `sigaction` is valid before setting handler fields.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = egress_launcher_signal_handler as *const () as usize;
        action.sa_flags = libc::SA_RESTART;

        let mut prev_term: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut prev_int: libc::sigaction = unsafe { std::mem::zeroed() };

        // SAFETY: valid `sigaction` pointers for SIGTERM and SIGINT.
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut prev_term) } != 0 {
            EGRESS_LAUNCHER_SIGNAL_PIPE_FD.store(-1, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut prev_int) } != 0 {
            let _ = unsafe { libc::sigaction(libc::SIGTERM, &prev_term, std::ptr::null_mut()) };
            EGRESS_LAUNCHER_SIGNAL_PIPE_FD.store(-1, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            read_fd,
            _write_fd: write_fd,
            prev_term,
            prev_int,
        })
    }

    fn drain_signals(&self) -> Vec<libc::c_int> {
        let mut out = Vec::new();
        let mut buf = [0_u8; 32];
        loop {
            // SAFETY: `read_fd` is open and `buf` is writable.
            let n =
                unsafe { libc::read(self.read_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                for &b in &buf[..n as usize] {
                    out.push(libc::c_int::from(b));
                }
            } else {
                break;
            }
        }
        out
    }
}

impl Drop for EgressSignalForwarder {
    fn drop(&mut self) {
        EGRESS_LAUNCHER_SIGNAL_PIPE_FD.store(-1, Ordering::SeqCst);
        // SAFETY: restoring the prior dispositions saved in `install`.
        let _ = unsafe { libc::sigaction(libc::SIGTERM, &self.prev_term, std::ptr::null_mut()) };
        let _ = unsafe { libc::sigaction(libc::SIGINT, &self.prev_int, std::ptr::null_mut()) };
    }
}

fn open_child_pidfd(child: &Child) -> io::Result<OwnedFd> {
    let pid = libc::pid_t::try_from(child.id())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "child pid out of range"))?;
    // SAFETY: `child` is unreaped so `pid` identifies this exact child process.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            pid,
            libc::PIDFD_NONBLOCK as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pidfd_open` returned a fresh file descriptor owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

fn send_pidfd_signal(pidfd: &OwnedFd, sig: libc::c_int) {
    // SAFETY: `pidfd` is open for this unreaped child; null siginfo is permitted.
    let _ = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0_u32,
        )
    };
}

fn wait_child_forwarding_signals(
    child: &mut Child,
    forwarder: &EgressSignalForwarder,
) -> io::Result<ExitStatus> {
    let pidfd = match open_child_pidfd(child) {
        Ok(fd) => fd,
        Err(_) => {
            let pid = child.id() as libc::pid_t;
            for sig in forwarder.drain_signals() {
                // SAFETY: child is unreaped.
                let _ = unsafe { libc::kill(pid, sig) };
            }
            return child.wait();
        }
    };
    for sig in forwarder.drain_signals() {
        send_pidfd_signal(&pidfd, sig);
    }
    loop {
        let mut fds = [
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: forwarder.read_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` points to 2 valid `pollfd` entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                for sig in forwarder.drain_signals() {
                    send_pidfd_signal(&pidfd, sig);
                }
                continue;
            }
            return Err(error);
        }
        if (fds[1].revents & libc::POLLIN) != 0 {
            for sig in forwarder.drain_signals() {
                send_pidfd_signal(&pidfd, sig);
            }
        }
        if (fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
            return child.wait();
        }
    }
}

pub fn run_app_egress_launcher(arguments: &[OsString]) -> i32 {
    match run_app_egress_launcher_inner(arguments, true) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("SeedDesk app egress launcher failed: {error:#}");
            1
        }
    }
}

fn run_app_egress_launcher_inner(
    arguments: &[OsString],
    install_signal_forwarding: bool,
) -> Result<i32> {
    let parsed = parse_app_egress_launcher_args(arguments)?;
    let meta = fs::metadata(&parsed.socket)
        .with_context(|| format!("inspect egress proxy socket {}", parsed.socket.display()))?;
    ensure!(
        meta.file_type().is_socket(),
        "egress proxy target {} is not a Unix domain socket",
        parsed.socket.display()
    );

    let mut bridge = LoopbackBridge::start(parsed.socket)?;
    let proxy_url = bridge.proxy_url();
    let forwarder = if install_signal_forwarding {
        Some(EgressSignalForwarder::install().context("install egress launcher signal handler")?)
    } else {
        None
    };

    let parent_pid = libc::pid_t::try_from(std::process::id())
        .context("current process identifier exceeds pid_t")?;

    let mut command = Command::new(&parsed.program);
    command
        .args(&parsed.args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env("HTTP_PROXY", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("https_proxy", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env("NO_PROXY", "localhost,127.0.0.1,::1")
        .env("no_proxy", "localhost,127.0.0.1,::1");

    // SAFETY: `pre_exec` invokes only async-signal-safe syscalls (`prctl`, `getppid`, `raise`).
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }

    let mut child = command.spawn().with_context(|| {
        format!(
            "spawn sandboxed program {}",
            Path::new(&parsed.program).display()
        )
    })?;

    let status = match &forwarder {
        Some(forwarder) => wait_child_forwarding_signals(&mut child, forwarder),
        None => child.wait(),
    }
    .context("wait for sandboxed program")?;

    drop(forwarder);
    bridge.shutdown();
    drop(bridge);

    Ok(if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    })
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FileQuestionReceiptKind {
    File,
    Directory,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionReceipt {
    pub(super) path: Vec<u8>,
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) kind: FileQuestionReceiptKind,
}

/// Wire mirror of `FileQuestionServiceReply` in `seeddesk-desktop`, restricted
/// to the variants the broker needs to inspect or emit when mediating paths
/// for a confined application.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FileQuestionReply {
    Chosen {
        version: u32,
        files: Vec<Vec<u8>>,
        replace: Vec<Vec<u8>>,
        filter: usize,
    },
    Selected {
        version: u32,
        selection: u64,
        files: Vec<Vec<u8>>,
        filter: usize,
        receipts: Vec<FileQuestionReceipt>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

impl FileQuestionReply {
    pub(super) fn version(&self) -> u32 {
        match self {
            Self::Chosen { version, .. }
            | Self::Selected { version, .. }
            | Self::Unavailable { version, .. } => *version,
        }
    }
}

pub(super) fn inspect_path_bearing_file_question_reply(body: &[u8]) -> Option<FileQuestionReply> {
    let parsed: FileQuestionReply = serde_json::from_slice(body).ok()?;
    match &parsed {
        FileQuestionReply::Chosen { files, .. } | FileQuestionReply::Selected { files, .. }
            if !files.is_empty() =>
        {
            Some(parsed)
        }
        _ => None,
    }
}

/// Encode a fail-closed `FileQuestionReply::Unavailable` response so a
/// mediation failure never leaks raw host paths to a confined application.
pub(super) fn file_question_unavailable_body(version: u32, reason: &str) -> Vec<u8> {
    serde_json::to_vec(&FileQuestionReply::Unavailable {
        version,
        reason: reason.to_owned(),
    })
    .expect("serialize unavailable file question reply")
}

/// A chosen host object, opened with no link anywhere in its name, that a
/// document grant is given for. The grant hands on what was opened here and
/// never opens the name again, so it names exactly the object checked.
#[derive(Debug)]
pub(super) enum ChosenTarget {
    /// An existing regular file or folder, granted as itself (`AddFull`).
    Object {
        path: PathBuf,
        object: OwnedFd,
        directory: bool,
    },
    /// A file saved by name in `folder` (`AddNamedFull`): a new file, or a
    /// regular file the person approved replacing.
    Save { folder: OwnedFd, name: OsString },
}

impl ChosenTarget {
    pub(super) fn name(&self) -> Option<&OsStr> {
        match self {
            Self::Object { path, .. } => path.file_name(),
            Self::Save { name, .. } => Some(name),
        }
    }
}

/// Rewrites host paths via `grant_document` on link-free opened targets; fails closed to
/// `FileQuestionReply::Unavailable` if any path is invalid, traverses a link, or fails grant.
pub(super) fn mediate_file_question_reply_with(
    reply: FileQuestionReply,
    mut grant_document: impl FnMut(ChosenTarget) -> Result<PathBuf>,
) -> Vec<u8> {
    let version = reply.version();
    let mediated = (|| -> Result<FileQuestionReply> {
        match reply {
            FileQuestionReply::Chosen {
                version,
                files,
                replace,
                filter,
            } => {
                let mut mapped = BTreeMap::<Vec<u8>, Vec<u8>>::new();
                let mut mediated_files = Vec::with_capacity(files.len());
                for raw in &files {
                    let host_path = validated_file_question_path(raw)?;
                    let target = classify_chosen_target(&host_path, &replace, raw)?;
                    let sandbox_path = grant_document(target)?;
                    let sandbox_bytes = sandbox_path.as_os_str().as_bytes().to_vec();
                    ensure!(
                        !sandbox_bytes.is_empty() && !sandbox_bytes.contains(&0),
                        "mediated document path is invalid"
                    );
                    mapped.insert(raw.clone(), sandbox_bytes.clone());
                    mediated_files.push(sandbox_bytes);
                }
                let mediated_replace = replace
                    .into_iter()
                    .map(|raw| {
                        mapped
                            .get(&raw)
                            .cloned()
                            .context("replace entry did not match a chosen file")
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(FileQuestionReply::Chosen {
                    version,
                    files: mediated_files,
                    replace: mediated_replace,
                    filter,
                })
            }
            FileQuestionReply::Selected {
                version,
                selection,
                files,
                filter,
                receipts,
            } => {
                ensure!(
                    receipts.is_empty() || receipts.len() == files.len(),
                    "file question selection receipts do not match file list"
                );
                let mut mediated_files = Vec::with_capacity(files.len());
                let mut mediated_receipts = Vec::with_capacity(receipts.len());
                for (index, raw) in files.iter().enumerate() {
                    let host_path = validated_file_question_path(raw)?;
                    let target = open_selected_target(host_path, receipts.get(index))?;
                    let sandbox_path = grant_document(target)?;
                    let sandbox_bytes = sandbox_path.as_os_str().as_bytes().to_vec();
                    ensure!(
                        !sandbox_bytes.is_empty() && !sandbox_bytes.contains(&0),
                        "mediated document path is invalid"
                    );
                    if let Some(receipt) = receipts.get(index) {
                        let mut updated = receipt.clone();
                        updated.path = sandbox_bytes.clone();
                        mediated_receipts.push(updated);
                    }
                    mediated_files.push(sandbox_bytes);
                }
                Ok(FileQuestionReply::Selected {
                    version,
                    selection,
                    files: mediated_files,
                    filter,
                    receipts: mediated_receipts,
                })
            }
            FileQuestionReply::Unavailable { version, reason } => {
                Ok(FileQuestionReply::Unavailable { version, reason })
            }
        }
    })();

    match mediated {
        Ok(reply) => {
            let encoded =
                serde_json::to_vec(&reply).expect("serialize mediated file question reply");
            if encoded.len() <= MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
                encoded
            } else {
                file_question_unavailable_body(
                    version,
                    "The granted file selection exceeds the service reply limit.",
                )
            }
        }
        Err(error) => {
            warn!(
                event = "sandbox_file_question_mediation_failed",
                error = %format_args!("{error:#}"),
                "refusing to return unmediated host paths to a confined application"
            );
            file_question_unavailable_body(
                version,
                "SeedDesk could not grant sandboxed document access for the selected file.",
            )
        }
    }
}

/// Mediate a path-bearing `FileQuestionReply` through `org.freedesktop.portal.Documents`
/// on the launch's broker-authenticated private bus. Must be called off the
/// compositor event loop (e.g. inside `launch_worker`).
pub(super) fn mediate_file_question_reply_over_bus(
    registered_bus: Option<&service_principals::RegisteredBusIdentity>,
    sandbox_app_id: &str,
    reply: FileQuestionReply,
) -> Vec<u8> {
    let version = reply.version();
    let Some(bus) = registered_bus else {
        warn!(
            event = "sandbox_file_question_no_registered_bus",
            sandbox_app_id,
            "confined application has no authenticated private bus for Documents mediation"
        );
        return file_question_unavailable_body(
            version,
            "SeedDesk could not reach the document portal for this sandboxed application.",
        );
    };
    mediate_file_question_reply_with(reply, |target| {
        grant_document_over_bus(bus, sandbox_app_id, target)
    })
}

fn validated_file_question_path(raw: &[u8]) -> Result<PathBuf> {
    ensure!(
        !raw.is_empty() && raw.len() <= MAX_LAUNCH_PARAMETER_BYTES && !raw.contains(&0),
        "file question reply contains an invalid path"
    );
    let path = PathBuf::from(OsString::from_vec(raw.to_vec()));
    ensure!(
        path.is_absolute(),
        "file question reply path must be absolute"
    );
    Ok(path)
}

/// Opens what a `Chosen` path names, with no link anywhere in its name: an
/// existing regular file or folder as itself, or, for a new file or a
/// regular file the person approved replacing, the folder it is saved in.
fn classify_chosen_target(
    host_path: &Path,
    replace: &[Vec<u8>],
    raw: &[u8],
) -> Result<ChosenTarget> {
    use seeddesk_core::link_free::{open_link_free, stat_entry, ObjectKind};
    use std::os::fd::AsFd;
    let explicitly_replacing = replace.iter().any(|entry| entry == raw);
    if !explicitly_replacing {
        match open_link_free(host_path, ObjectKind::Either, false) {
            Ok(object) => {
                let directory = opened_is_directory(&object)?;
                return Ok(ChosenTarget::Object {
                    path: host_path.to_owned(),
                    object,
                    directory,
                });
            }
            // A non-existent path in `Chosen` is a new save destination.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).context("open the chosen object without following a link")
            }
        }
    }
    let name = host_path
        .file_name()
        .filter(|name| !name.is_empty())
        .context("save target has no file name")?;
    let parent = host_path
        .parent()
        .context("save target has no parent directory")?;
    let folder = open_link_free(parent, ObjectKind::Folder, false)
        .context("open the save folder without following a link")?;
    match stat_entry(folder.as_fd(), name) {
        Ok(stat) => {
            let file_type = rustix::fs::FileType::from_raw_mode(stat.st_mode);
            ensure!(
                file_type != rustix::fs::FileType::Directory,
                "a directory cannot be a save-overwrite target"
            );
            ensure!(
                file_type == rustix::fs::FileType::RegularFile,
                "refusing to save over a link or a special file"
            );
            ensure!(
                explicitly_replacing,
                "a save target appeared without approval to replace it"
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect the save target"),
    }
    Ok(ChosenTarget::Save {
        folder,
        name: name.to_owned(),
    })
}

/// Opens a `Selected` path with no links; when a receipt is present, refuses any object whose type,
/// device, or inode differs from what was selected.
fn open_selected_target(
    host_path: PathBuf,
    receipt: Option<&FileQuestionReceipt>,
) -> Result<ChosenTarget> {
    use seeddesk_core::link_free::{open_link_free, ObjectKind};
    let kind = match receipt.map(|receipt| receipt.kind) {
        Some(FileQuestionReceiptKind::Directory) => ObjectKind::Folder,
        Some(FileQuestionReceiptKind::File) => ObjectKind::File,
        None => ObjectKind::Either,
    };
    let object = open_link_free(&host_path, kind, false)
        .context("open the selected object without following a link")?;
    let stat = rustix::fs::fstat(&object).context("inspect the selected object")?;
    if let Some(receipt) = receipt {
        ensure!(
            (stat.st_dev, stat.st_ino) == (receipt.device, receipt.inode),
            "the selected object is not the one the person selected"
        );
    }
    let directory =
        rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Directory;
    Ok(ChosenTarget::Object {
        path: host_path,
        object,
        directory,
    })
}

fn opened_is_directory(object: &OwnedFd) -> Result<bool> {
    let stat = rustix::fs::fstat(object).context("inspect the chosen object")?;
    Ok(rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Directory)
}

fn grant_document_over_bus(
    bus: &service_principals::RegisteredBusIdentity,
    sandbox_app_id: &str,
    target: ChosenTarget,
) -> Result<PathBuf> {
    ensure!(
        bus.revalidate(),
        "launch private bus identity is no longer valid"
    );
    let binding = bus.binding();
    let socket_path = Path::new(OsStr::from_bytes(&binding.socket));
    let mut connection = DbusConnection::open(socket_path, binding.uid)
        .context("connect to launch private bus for Documents portal mediation")?;
    ensure!(
        bus.revalidate(),
        "launch private bus changed while connecting for Documents mediation"
    );

    // Ensure Documents is active on the launch's private bus and pin its unique owner.
    let start_serial = connection.send(
        DbusMessage::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName").with_body(
            vec![
                DbusValue::Str(DOCUMENTS_NAME.to_owned()),
                DbusValue::Uint32(0),
            ],
        ),
    )?;
    let _ = connection
        .await_reply(start_serial)
        .context("activate org.freedesktop.portal.Documents on launch bus")?;

    let owner_serial = connection.send(
        DbusMessage::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![DbusValue::Str(DOCUMENTS_NAME.to_owned())]),
    )?;
    let owner_reply = connection
        .await_reply(owner_serial)
        .context("resolve org.freedesktop.portal.Documents unique owner")?;
    let owner = owner_reply
        .body
        .first()
        .and_then(DbusValue::as_str)
        .filter(|name| name.starts_with(':'))
        .context("Documents portal returned an invalid unique owner")?
        .to_owned();

    let version_serial = connection.send(
        DbusMessage::call(&owner, DOCUMENTS_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            DbusValue::Str(DOCUMENTS_INTERFACE.to_owned()),
            DbusValue::Str("version".to_owned()),
        ]),
    )?;
    let version_reply = connection
        .await_reply(version_serial)
        .context("query Documents portal version")?;
    match version_reply.body.as_slice() {
        [DbusValue::Variant(value)]
            if value
                .as_i64()
                .is_some_and(|version| version >= i64::from(DOCUMENTS_MINIMUM_VERSION)) => {}
        _ => bail!("Documents portal does not support version {DOCUMENTS_MINIMUM_VERSION}"),
    }

    let basename = target
        .name()
        .map(OsStr::as_bytes)
        .filter(|name| !name.is_empty() && !name.contains(&0))
        .context("selected path has no valid file name")?
        .to_vec();
    let directory = matches!(
        target,
        ChosenTarget::Object {
            directory: true,
            ..
        }
    );
    let for_save = matches!(target, ChosenTarget::Save { .. });

    let mut flags =
        DOCUMENT_FLAG_REUSE_EXISTING | DOCUMENT_FLAG_PERSISTENT | DOCUMENT_FLAG_AS_NEEDED_BY_APP;
    if directory {
        flags |= DOCUMENT_FLAG_DIRECTORY;
    }
    let permissions: &[&str] = if for_save {
        &["read", "write", "grant-permissions"]
    } else {
        &["read", "grant-permissions"]
    };

    // Each grant hands on the descriptor opened when the answer was checked,
    // never a name opened again.
    let document_id = match target {
        ChosenTarget::Save { folder, .. } => {
            let mut call =
                DbusMessage::call(&owner, DOCUMENTS_PATH, DOCUMENTS_INTERFACE, "AddNamedFull");
            let handle = call.attach_unix_fd(folder)?;
            call.body = vec![
                handle,
                dbus_byte_string(&basename),
                DbusValue::Uint32(flags),
                DbusValue::Str(sandbox_app_id.to_owned()),
                DbusValue::strings(
                    permissions
                        .iter()
                        .map(|permission| (*permission).to_owned()),
                ),
            ];
            ensure!(bus.revalidate(), "launch bus changed before AddNamedFull");
            let serial = connection.send(call)?;
            let reply = connection
                .await_reply(serial)
                .context("AddNamedFull on Documents portal")?;
            let [DbusValue::Str(doc_id), _extra] = reply.body.as_slice() else {
                bail!("Documents portal returned an invalid AddNamedFull reply");
            };
            doc_id.clone()
        }
        ChosenTarget::Object { object, .. } => {
            let mut call =
                DbusMessage::call(&owner, DOCUMENTS_PATH, DOCUMENTS_INTERFACE, "AddFull");
            let handle = call.attach_unix_fd(object)?;
            call.body = vec![
                DbusValue::Array {
                    element: "h".to_owned(),
                    items: vec![handle],
                },
                DbusValue::Uint32(flags),
                DbusValue::Str(sandbox_app_id.to_owned()),
                DbusValue::strings(
                    permissions
                        .iter()
                        .map(|permission| (*permission).to_owned()),
                ),
            ];
            ensure!(bus.revalidate(), "launch bus changed before AddFull");
            let serial = connection.send(call)?;
            let reply = connection
                .await_reply(serial)
                .context("AddFull on Documents portal")?;
            let [DbusValue::Array { element, items }, _extra] = reply.body.as_slice() else {
                bail!("Documents portal returned an invalid AddFull reply");
            };
            ensure!(
                element == "s" && items.len() == 1,
                "Documents portal returned an invalid AddFull document list"
            );
            items[0]
                .as_str()
                .context("Documents portal returned a non-text document ID")?
                .to_owned()
        }
    };

    ensure!(
        valid_document_id(&document_id),
        "Documents portal returned an invalid document ID"
    );
    ensure!(
        bus.revalidate(),
        "launch bus changed during Documents grant"
    );

    Ok(Path::new(FLATPAK_DOC_SANDBOX_PATH)
        .join(&document_id)
        .join(OsStr::from_bytes(&basename)))
}

fn dbus_byte_string(bytes: &[u8]) -> DbusValue {
    let mut items = Vec::with_capacity(bytes.len() + 1);
    items.extend(bytes.iter().copied().map(DbusValue::Byte));
    items.push(DbusValue::Byte(0));
    DbusValue::Array {
        element: "y".to_owned(),
        items,
    }
}

fn valid_document_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DOCUMENT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{
        ApplicationLauncher, ApplicationSource, ApplicationSpec, ApplicationValue,
        ApplicationWorkingDirectory,
    };
    use std::io::{BufRead, BufReader};
    use std::net::{SocketAddr, TcpListener, TcpStream};

    fn test_app_session(home: &Path, _runtime_root: &Path) -> ApplicationSession {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let layout = crate::locations::RuntimeLocations::for_account(uid, home).unwrap();
        ApplicationSession {
            runtime_export_launcher: Default::default(),
            user: "sandbox-test".to_owned(),
            uid,
            gid,
            home: home.to_path_buf(),
            run_id: "sandbox-test-run".to_owned(),
            layout,
            harness: None,
        }
    }

    fn base_active_app(executable: &Path, with_holder: bool) -> ActiveApplication {
        let (launcher, launcher_executable) = if with_holder {
            (
                Some(ApplicationLauncher {
                    source: ApplicationSource::Bundled {
                        artifact: "session-bus-holder".to_owned(),
                    },
                    arguments: vec![
                        "--config-file=/run/user/1000/seeddesk/session-bus.conf".to_owned(),
                        "--socket-directory=/run/user/1000/seeddesk/bus".to_owned(),
                        "--sandbox-config-file=/run/user/1000/seeddesk/sandbox-bus.conf".to_owned(),
                        "--document-services".to_owned(),
                        "--session-services".to_owned(),
                        "--cooperation-registry=/run/user/1000/seeddesk/cooperation.json"
                            .to_owned(),
                        "--".to_owned(),
                    ],
                }),
                Some(PathBuf::from("/retained/session-bus-holder")),
            )
        } else {
            (None, None)
        };
        ActiveApplication {
            spec: ApplicationSpec {
                launcher,
                id: "demo-app".to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: "app-demo".to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::from([
                    (
                        ATTENTION_SUBSCRIPTIONS_ENV.to_owned(),
                        ApplicationValue::Literal {
                            text: "1".to_owned(),
                        },
                    ),
                    (
                        "SSH_AUTH_SOCK".to_owned(),
                        ApplicationValue::Literal {
                            text: "/run/user/1000/ssh-agent.sock".to_owned(),
                        },
                    ),
                ]),
                display_server: ApplicationDisplayServer::Wayland,
                background: Some(vec![ApplicationValue::Literal {
                    text: "--seeddesk-background".to_owned(),
                }]),
            },
            executable: executable.to_path_buf(),
            launcher_executable,
            registry_directory: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            build_id: Some("test-build".to_owned()),
            app_sandbox: None,
        }
    }

    fn test_surroundings<'a>(
        launch_runtime: &'a Path,
        idle_socket: &'a Path,
        notify_socket: &'a Path,
        net_acct: &'a Path,
        io_acct: &'a Path,
    ) -> LaunchSurroundings<'a> {
        LaunchSurroundings {
            background_work_available: false,
            gpu_environment: &[],
            runtime_directory: launch_runtime,
            wayland_display: Path::new("wayland-0"),
            session_control_notify: notify_socket,
            idle_inhibitor_socket: idle_socket,
            application_network_accounting: net_acct,
            process_io_accounting: io_acct,
            x_display: None,
            x_input_method: false,
            input_method_environment: &[],
            activation_token: None,
        }
    }

    fn require_real_bwrap() {
        ensure_bwrap_available()
            .expect("bubblewrap must be installed for real-bwrap sandbox tests");
    }

    /// `.init_array` entry runs before `main` (and test-harness stdout) while single-threaded, as
    /// namespace setup requires, so the test binary can act as the broker's app-home assembly.
    #[used]
    #[link_section = ".init_array"]
    static HOME_ASSEMBLY_TEST_ENTRY: extern "C" fn(
        libc::c_int,
        *const *const libc::c_char,
        *const *const libc::c_char,
    ) = home_assembly_test_entry;

    extern "C" fn home_assembly_test_entry(
        argc: libc::c_int,
        argv: *const *const libc::c_char,
        _environment: *const *const libc::c_char,
    ) {
        if argc < 2 || argv.is_null() {
            return;
        }
        // SAFETY: glibc passes `argc` valid NUL-terminated arguments.
        let arguments = (0..argc as usize)
            .map(|index| unsafe {
                OsStr::from_bytes(std::ffi::CStr::from_ptr(*argv.add(index)).to_bytes())
                    .to_os_string()
            })
            .collect::<Vec<_>>();
        if arguments[1] != APP_HOME_ASSEMBLY_ARGUMENT {
            return;
        }
        std::process::exit(run_app_home_assembly(&arguments[2..]));
    }

    /// A test's broker shim's branch for the app-home assembly, which runs
    /// outside the sandbox: this test executable runs it
    /// ([`HOME_ASSEMBLY_TEST_ENTRY`]).
    fn home_assembly_shim_branch(test_executable: &Path) -> String {
        format!(
            "if [ \"$1\" = \"{APP_HOME_ASSEMBLY_ARGUMENT}\" ]; then exec \"{}\" \"$@\"; fi\n",
            test_executable.display()
        )
    }

    /// Bubblewrap's own `--` in a sandboxed command's arguments: the first
    /// after Bubblewrap itself, past the app-home assembly's separator.
    fn bwrap_separator(arguments: &[OsString]) -> usize {
        let bwrap = arguments
            .iter()
            .position(|argument| argument == BUBBLEWRAP_PATH)
            .expect("the command starts Bubblewrap");
        bwrap
            + arguments[bwrap..]
                .iter()
                .position(|argument| argument == "--")
                .expect("Bubblewrap's arguments end with --")
    }

    fn run_confined_shell_script(
        home: &Path,
        runtime_root: &Path,
        launch_runtime: &Path,
        capabilities: AppCapabilities,
        parameters: &BTreeMap<String, Vec<u8>>,
        script: &str,
    ) -> std::process::Output {
        require_real_bwrap();
        let session = test_app_session(home, runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities,
        };
        let prepared = prepare_app_sandbox(&metadata, &session.home, session.uid, launch_runtime)
            .unwrap()
            .with_open_path(
                parameters,
                &session.home,
                None,
                &[],
                seeddesk_core::protected_places::ProtectedPlaces::default,
            )
            .unwrap();
        run_prepared_shell_script(
            &session,
            runtime_root,
            launch_runtime,
            prepared,
            parameters,
            script,
        )
    }

    /// Test broker shim invoking this test binary for both the app-home assembly
    /// (`HOME_ASSEMBLY_TEST_ENTRY`) and the in-sandbox open-path check
    /// (`open_path_check_subprocess_entry`).
    struct OpenPathCheckShim {
        test_executable: PathBuf,
    }

    impl OpenPathCheckShim {
        fn install(directory: &Path) -> Self {
            let test_executable = std::env::current_exe().unwrap();
            let shim = directory.join("seeddesk-open-path-check-shim");
            seeddesk_atomic_file::write(
                &shim,
                format!(
                    "#!/usr/bin/sh\nset -eu\n\
                     {assembly}\
                     [ \"$1\" = \"{APP_OPEN_PATH_CHECK_ARGUMENT}\" ]\n\
                     shift\n\
                     i=0\n\
                     for argument in \"$@\"; do export \"SEEDDESK_TEST_OPEN_PATH_CHECK_ARG$i=$argument\"; i=$((i+1)); done\n\
                     export SEEDDESK_TEST_OPEN_PATH_CHECK_ARGC=\"$i\"\n\
                     exec \"{}\" --exact compositor::application_sandbox::tests::open_path_check_subprocess_entry --nocapture --quiet\n",
                    test_executable.display(),
                    assembly = home_assembly_shim_branch(&test_executable),
                ),
            )
            .unwrap();
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
            TEST_BROKER_EXECUTABLE.with(|test| *test.borrow_mut() = Some(shim));
            Self { test_executable }
        }

        /// `command` with this test binary bound read-only inside its
        /// sandbox, so the shim can run it there.
        fn bind_test_executable(&self, command: &Command) -> Command {
            let mut arguments = command.get_args().map(OsStr::to_owned).collect::<Vec<_>>();
            let separator = bwrap_separator(&arguments);
            arguments.splice(
                separator..separator,
                [
                    OsString::from("--ro-bind"),
                    self.test_executable.as_os_str().to_owned(),
                    self.test_executable.as_os_str().to_owned(),
                ],
            );
            let mut rebuilt = Command::new(command.get_program());
            rebuilt.args(arguments);
            if let Some(directory) = command.get_current_dir() {
                rebuilt.current_dir(directory);
            }
            rebuilt.env_clear();
            for (name, value) in std::env::vars_os() {
                if !command.get_envs().any(|(changed, _)| changed == name) {
                    rebuilt.env(name, value);
                }
            }
            for (name, value) in command.get_envs() {
                if let Some(value) = value {
                    rebuilt.env(name, value);
                }
            }
            rebuilt
        }
    }

    impl Drop for OpenPathCheckShim {
        fn drop(&mut self) {
            TEST_BROKER_EXECUTABLE.with(|test| *test.borrow_mut() = None);
        }
    }

    fn run_prepared_shell_script(
        session: &ApplicationSession,
        runtime_root: &Path,
        launch_runtime: &Path,
        prepared: PreparedAppSandbox,
        parameters: &BTreeMap<String, Vec<u8>>,
        script: &str,
    ) -> std::process::Output {
        let home = session.home.as_path();
        let shim = prepared
            .open_path
            .is_some()
            .then(|| OpenPathCheckShim::install(launch_runtime));
        let mut app = base_active_app(Path::new("/usr/bin/sh"), false);
        app.spec.arguments = vec![
            ApplicationValue::Literal {
                text: "-c".to_owned(),
            },
            ApplicationValue::Literal {
                text: script.to_owned(),
            },
        ];
        app.app_sandbox = Some(prepared.metadata.clone());

        let idle_socket = runtime_root.join("seeddesk/idle-inhibitor");
        let notify_socket = runtime_root.join("seeddesk/notify");
        let net_acct = runtime_root.join("seeddesk/net-acct");
        let io_acct = runtime_root.join("seeddesk/io-acct");
        let placement = test_surroundings(
            launch_runtime,
            &idle_socket,
            &notify_socket,
            &net_acct,
            &io_acct,
        );
        let command = registered_application_command_with_sandbox(
            &app,
            session,
            &placement,
            home,
            parameters,
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .unwrap();
        let output = match &shim {
            Some(shim) => shim.bind_test_executable(&command).output(),
            None => {
                let mut command = command;
                command.output()
            }
        }
        .expect("execute confined bwrap command");
        drop(prepared);
        output
    }

    /// Dual subprocess entrypoint (under `SEEDDESK_TEST_OPEN_PATH_CHECK_ARGC`) and standalone test
    /// verifying the open-path check refuses non-mount targets and unknown args.
    #[test]
    fn open_path_check_subprocess_entry() {
        if let Some(count) = std::env::var_os("SEEDDESK_TEST_OPEN_PATH_CHECK_ARGC") {
            let count: usize = count.to_str().unwrap().parse().unwrap();
            let arguments = (0..count)
                .map(|index| {
                    std::env::var_os(format!("SEEDDESK_TEST_OPEN_PATH_CHECK_ARG{index}")).unwrap()
                })
                .collect::<Vec<_>>();
            std::process::exit(run_app_open_path_check(&arguments));
        }

        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain.txt");
        seeddesk_atomic_file::write(&plain, b"plain").unwrap();
        let metadata = fs::metadata(&plain).unwrap();
        let arguments = |pair: String| {
            vec![
                OsString::from("--expect"),
                OsString::from(pair),
                plain.as_os_str().to_owned(),
                OsString::from("--"),
                OsString::from("/usr/bin/true"),
            ]
        };
        assert_eq!(
            run_app_open_path_check(&arguments(format!("{}:{}", metadata.dev(), metadata.ino()))),
            1,
            "a file that is no mount of its own never becomes the program"
        );
        assert_eq!(
            run_app_open_path_check(&arguments("not-a-pair".to_owned())),
            1
        );
    }

    #[test]
    fn the_app_home_assembly_refuses_arguments_it_does_not_know() {
        let entry = |kind: &str, access: &str, place: &str| {
            [kind, access, "/source", place]
                .map(OsString::from)
                .to_vec()
        };
        let parse = |entries: Vec<Vec<OsString>>, separator: bool| {
            let mut arguments = vec![OsString::from("/home-data")];
            arguments.extend(entries.into_iter().flatten());
            if separator {
                arguments.push(OsString::from("--"));
            }
            arguments.push(OsString::from(BUBBLEWRAP_PATH));
            home_assembly::parse_app_home_assembly_args(&arguments)
        };
        let parsed = parse(
            vec![
                entry("--file", "--ro", "a/file"),
                entry("--folder", "--rw", ".hidden/folder"),
            ],
            true,
        )
        .unwrap();
        assert_eq!(parsed.home, Path::new("/home-data"));
        assert_eq!(parsed.program, BUBBLEWRAP_PATH);
        assert_eq!(
            parsed.entries,
            [
                home_assembly::AssemblyEntry {
                    kind: seeddesk_core::mount_assembly::Kind::File,
                    read_only: true,
                    source: PathBuf::from("/source"),
                    place: PathBuf::from("a/file"),
                },
                home_assembly::AssemblyEntry {
                    kind: seeddesk_core::mount_assembly::Kind::Folder,
                    read_only: false,
                    source: PathBuf::from("/source"),
                    place: PathBuf::from(".hidden/folder"),
                },
            ]
        );
        parse(vec![entry("--dir", "--ro", "a")], true).unwrap_err();
        parse(vec![entry("--file", "--readonly", "a")], true).unwrap_err();
        parse(vec![entry("--file", "--ro", "a")], false).unwrap_err();
        for place in ["/a", "", "..", "a/../b", "a/./b", "./a"] {
            parse(vec![entry("--file", "--ro", place)], true)
                .expect_err(&format!("place {place:?}"));
        }
        let mut relative = entry("--file", "--ro", "a");
        relative[2] = OsString::from("source");
        parse(vec![relative], true).unwrap_err();
        parse(vec![entry("--file", "--ro", "a")[..3].to_vec()], true).unwrap_err();
        home_assembly::parse_app_home_assembly_args(
            &["home", "--", BUBBLEWRAP_PATH].map(OsString::from),
        )
        .unwrap_err();
        home_assembly::parse_app_home_assembly_args(&["/home", "--"].map(OsString::from))
            .unwrap_err();
        // Refused before any namespace is entered.
        assert_eq!(run_app_home_assembly(&[]), 1);
        let entries = parsed.entries.clone();
        let mut built = home_assembly::home_assembly_arguments(Path::new("/home-data"), &entries);
        built.push(OsString::from(BUBBLEWRAP_PATH));
        assert_eq!(
            home_assembly::parse_app_home_assembly_args(&built)
                .unwrap()
                .entries,
            entries
        );
    }

    #[test]
    fn only_binds_strictly_below_the_home_are_taken_for_the_assembly() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let file = temp.path().join("file");
        let folder = temp.path().join("folder");
        fs::create_dir_all(&folder).unwrap();
        seeddesk_atomic_file::write(&file, b"").unwrap();
        let path = |path: &Path| path.as_os_str().to_owned();
        let arguments = vec![
            OsString::from("--unshare-user"),
            OsString::from("--bind"),
            path(&folder),
            path(&home),
            OsString::from("--ro-bind"),
            path(&file),
            path(&home.join("a/file")),
            OsString::from("--ro-bind-try"),
            path(&temp.path().join("missing")),
            path(&home.join("missing")),
            OsString::from("--bind-try"),
            path(&folder),
            path(&home.join("folder")),
            OsString::from("--ro-bind"),
            path(&folder),
            path(&temp.path().join("elsewhere")),
            OsString::from("--setenv"),
            path(&home.join("not-a-place")),
            OsString::from("x"),
            OsString::from("--"),
            OsString::from("--bind"),
            path(&file),
            path(&home.join("argument")),
        ];
        let (kept, mounts) = take_home_mounts(arguments.clone(), &home).unwrap();
        assert_eq!(
            mounts,
            [
                HomeMount {
                    source: file.clone(),
                    place: PathBuf::from("a/file"),
                    folder: false,
                    read_only: true,
                    optional: false,
                },
                HomeMount {
                    source: folder.clone(),
                    place: PathBuf::from("folder"),
                    folder: true,
                    read_only: false,
                    optional: true,
                },
            ]
        );
        let expected = [&arguments[..4], &arguments[13..]].concat();
        assert_eq!(kept, expected);
        take_home_mounts(vec![OsString::from("--overlay")], &home).unwrap_err();
        take_home_mounts(
            vec![OsString::from("--bind"), path(&home.join("missing"))],
            &home,
        )
        .unwrap_err();
        take_home_mounts(
            vec![
                OsString::from("--bind"),
                path(&temp.path().join("missing")),
                path(&home.join("x")),
            ],
            &home,
        )
        .unwrap_err();
    }

    fn minimal_bwrap_arguments(home: &Path) -> Vec<OsString> {
        let mut arguments = [
            "--die-with-parent",
            "--unshare-user",
            "--unshare-pid",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--ro-bind",
            "/usr",
            "/usr",
        ]
        .map(OsString::from)
        .to_vec();
        for alias in SYSTEM_ALIASES {
            if let Ok(target) = fs::read_link(alias) {
                arguments.extend([OsString::from("--symlink"), target.into(), alias.into()]);
            } else if Path::new(alias).is_dir() {
                arguments.extend(["--ro-bind", alias, alias].map(OsString::from));
            }
        }
        arguments.extend([
            OsString::from("--bind"),
            home.as_os_str().to_owned(),
            home.as_os_str().to_owned(),
        ]);
        arguments
    }

    /// The app-home assembly over `home` with `entries`, started as the
    /// broker starts it, with this test executable as the broker
    /// ([`HOME_ASSEMBLY_TEST_ENTRY`]), becoming Bubblewrap with `bwrap`.
    fn home_assembly_command(
        home: &Path,
        entries: &[home_assembly::AssemblyEntry],
        bwrap: &[OsString],
    ) -> Command {
        let mut prefix = user_namespace_prefix(Path::new(USER_NAMESPACE_EXEC));
        prefix.push(std::env::current_exe().unwrap().into_os_string());
        let mut command = Command::new(&prefix[0]);
        command
            .args(&prefix[1..])
            .arg(APP_HOME_ASSEMBLY_ARGUMENT)
            .args(home_assembly::home_assembly_arguments(home, entries))
            .arg(BUBBLEWRAP_PATH)
            .args(bwrap);
        command
    }

    fn assembly_entry(
        kind: seeddesk_core::mount_assembly::Kind,
        read_only: bool,
        source: &Path,
        place: &str,
    ) -> home_assembly::AssemblyEntry {
        home_assembly::AssemblyEntry {
            kind,
            read_only,
            source: source.to_owned(),
            place: PathBuf::from(place),
        }
    }

    #[test]
    fn bwrap_home_assembly_mounts_each_entry_at_its_place() {
        use seeddesk_core::mount_assembly::Kind;
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home-data");
        let sources = temp.path().join("sources");
        fs::create_dir_all(home.join("folder-place")).unwrap();
        seeddesk_atomic_file::write(home.join("file-place"), b"").unwrap();
        fs::create_dir_all(sources.join("folder/nested")).unwrap();
        fs::create_dir_all(sources.join("nested")).unwrap();
        seeddesk_atomic_file::write(sources.join("file"), b"file-content").unwrap();
        seeddesk_atomic_file::write(sources.join("folder/inside"), b"folder-content").unwrap();
        seeddesk_atomic_file::write(sources.join("nested/inner"), b"nested-content").unwrap();
        let pipe = sources.join("pipe");
        let pipe_name = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: the name is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(pipe_name.as_ptr(), 0o600) }, 0);
        seeddesk_atomic_file::write(home.join("pipe-place"), b"").unwrap();
        let entries = [
            assembly_entry(Kind::File, true, &sources.join("file"), "file-place"),
            assembly_entry(Kind::Folder, false, &sources.join("folder"), "folder-place"),
            assembly_entry(
                Kind::Folder,
                true,
                &sources.join("nested"),
                "folder-place/nested",
            ),
            assembly_entry(Kind::File, false, &pipe, "pipe-place"),
        ];
        let script = r#"
            set -u
            [ "$(cat "$1/file-place")" = file-content ] || { echo FILE_MISSING >&2; exit 70; }
            if (echo x > "$1/file-place") 2>/dev/null; then echo FILE_WRITABLE >&2; exit 71; fi # atomic-write: exempt a write the read-only mount must refuse
            [ "$(cat "$1/folder-place/inside")" = folder-content ] || { echo FOLDER_MISSING >&2; exit 72; }
            { echo written > "$1/folder-place/written.new" && mv -- "$1/folder-place/written.new" "$1/folder-place/written"; } || { echo FOLDER_READ_ONLY >&2; exit 73; }
            [ "$(cat "$1/folder-place/nested/inner")" = nested-content ] || { echo NESTED_MISSING >&2; exit 74; }
            if (echo x > "$1/folder-place/nested/x") 2>/dev/null; then echo NESTED_WRITABLE >&2; exit 75; fi # atomic-write: exempt a write the read-only mount must refuse
            [ -p "$1/pipe-place" ] || { echo PIPE_MISSING >&2; exit 76; }
            exit 0
        "#;
        let mut bwrap = minimal_bwrap_arguments(&home);
        bwrap.extend(
            [
                OsStr::new("--"),
                OsStr::new("/usr/bin/sh"),
                OsStr::new("-c"),
                OsStr::new(script),
                OsStr::new("sh"),
                home.as_os_str(),
            ]
            .map(OsStr::to_owned),
        );
        let output = home_assembly_command(&home, &entries, &bwrap)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"", "nothing but the program writes there");
        assert_eq!(
            fs::read(sources.join("folder/written")).unwrap(),
            b"written\n"
        );
        // The mounts were the assembly's own: the home on this computer is
        // unchanged.
        assert_eq!(fs::read(home.join("file-place")).unwrap(), b"");
        assert!(!home.join("folder-place/inside").exists());
    }

    #[test]
    fn bwrap_home_assembly_refuses_a_place_reached_through_a_link() {
        use seeddesk_core::mount_assembly::Kind;
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home-data");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let source_file = temp.path().join("source-file");
        let source_folder = temp.path().join("source-folder");
        seeddesk_atomic_file::write(&source_file, b"content").unwrap();
        fs::create_dir_all(&source_folder).unwrap();
        let marker = temp.path().join("ran");
        let cases = [
            (
                "file-place",
                outside.join("missing-file"),
                assembly_entry(Kind::File, true, &source_file, "file-place"),
            ),
            (
                "above",
                outside.join("missing-folder"),
                assembly_entry(Kind::Folder, false, &source_folder, "above/inner"),
            ),
        ];
        for (link, target, entry) in cases {
            std::os::unix::fs::symlink(&target, home.join(link)).unwrap();
            let mut bwrap = minimal_bwrap_arguments(&home);
            bwrap.extend(
                [
                    OsStr::new("--bind"),
                    temp.path().as_os_str(),
                    temp.path().as_os_str(),
                    OsStr::new("--"),
                    OsStr::new("/usr/bin/sh"),
                    OsStr::new("-c"),
                    OsStr::new(r#"echo ran > "$1.new" && mv -- "$1.new" "$1""#),
                    OsStr::new("sh"),
                    marker.as_os_str(),
                ]
                .map(OsStr::to_owned),
            );
            let output = home_assembly_command(&home, std::slice::from_ref(&entry), &bwrap)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{link}: stderr={stderr}");
            assert!(
                stderr.contains(&home_assembly::changed_while_starting(&entry.place)),
                "{link}: stderr={stderr}"
            );
            assert!(!target.exists(), "{link}: something was made at its target");
            assert!(!marker.exists(), "{link}: the program ran");
        }
    }

    /// Bubblewrap's report on `--info-fd` reaches the caller through the
    /// assembly, which keeps every inherited descriptor.
    #[test]
    fn bwrap_home_assembly_passes_bubblewraps_info_descriptor_on() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home-data");
        fs::create_dir_all(&home).unwrap();
        let (mut reader, writer) = std::io::pipe().unwrap();
        let info = Slot::BWRAP_INFO.number();
        let mut bwrap = vec![
            OsString::from("--info-fd"),
            OsString::from(info.to_string()),
        ];
        bwrap.extend(minimal_bwrap_arguments(&home));
        bwrap.extend(["--", "/usr/bin/true"].map(OsString::from));
        let mut command = home_assembly_command(&home, &[], &bwrap);
        let writer = OwnedFd::from(writer);
        let raw = writer.as_raw_fd();
        // SAFETY: only async-signal-safe `dup2` runs between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(raw, info as RawFd) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command.output().unwrap();
        drop(writer);
        let mut report = String::new();
        std::io::Read::read_to_string(&mut reader, &mut report).unwrap();
        assert!(
            output.status.success(),
            "{}: stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(report.contains("\"child-pid\""), "report={report:?}");
    }

    /// A program started through the assembly has SIGPIPE at its default,
    /// as one Bubblewrap started directly has: a pipeline ends quietly.
    #[test]
    fn bwrap_home_assembly_starts_the_program_with_sigpipe_at_its_default() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home-data");
        fs::create_dir_all(&home).unwrap();
        let mut bwrap = minimal_bwrap_arguments(&home);
        bwrap.extend(
            [
                "--",
                "/usr/bin/sh",
                "-c",
                r#"while IFS= read -r line; do case "$line" in SigIgn:*) echo "${line#SigIgn:}";; esac; done < /proc/$$/status"#,
            ]
            .map(OsString::from),
        );
        let output = home_assembly_command(&home, &[], &bwrap).output().unwrap();
        assert!(
            output.status.success(),
            "{}: stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let ignored =
            u64::from_str_radix(String::from_utf8_lossy(&output.stdout).trim(), 16).unwrap();
        assert_eq!(
            ignored & (1 << (libc::SIGPIPE - 1)),
            0,
            "SIGPIPE is ignored: SigIgn={ignored:x}"
        );
    }

    /// Verifies the in-sandbox open-path check allows only the broker's exact mount, refusing a
    /// different object, a hard link to the same inode that is not a mount, and a symlink.
    #[test]
    fn bwrap_open_path_check_passes_only_the_mounted_object_it_expects() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-check");
        let docs = home.join("Documents");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let chosen = docs.join("chosen.txt");
        seeddesk_atomic_file::write(&chosen, b"human-selected-document").unwrap();
        let parameters = BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            chosen.as_os_str().as_bytes().to_vec(),
        )]);
        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared = prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_runtime)
            .unwrap()
            .with_open_path(
                &parameters,
                &session.home,
                None,
                &[],
                seeddesk_core::protected_places::ProtectedPlaces::default,
            )
            .unwrap();
        let (device, inode) = {
            let target = prepared.open_path.as_ref().unwrap();
            (target.device, target.inode)
        };
        let hard_link = prepared.app_data_dir.join("hard-link.txt");
        fs::hard_link(&chosen, &hard_link).unwrap();
        std::os::unix::fs::symlink(&chosen, prepared.app_data_dir.join("soft-link.txt")).unwrap();
        let script = format!(
            r#"
            set -u
            broker="{broker}"
            run() {{ "$broker" {argument} --expect "$1" "$2" -- /usr/bin/sh -c 'exit 7'; }}
            run "{device}:{inode}" "{chosen}"; [ $? -eq 7 ] || {{ echo "MOUNT_ROOT_NOT_PASSED" >&2; exit 70; }}
            run "{device}:{other}" "{chosen}" 2>/dev/null; [ $? -eq 1 ] || {{ echo "OTHER_PAIR_PASSED" >&2; exit 71; }}
            run "{device}:{inode}" "$HOME/hard-link.txt" 2>/dev/null; [ $? -eq 1 ] || {{ echo "HARD_LINK_PASSED" >&2; exit 72; }}
            run "{device}:{inode}" "$HOME/soft-link.txt" 2>/dev/null; [ $? -eq 1 ] || {{ echo "SOFT_LINK_PASSED" >&2; exit 73; }}
            exit 0
            "#,
            broker = launch_runtime
                .join("seeddesk-open-path-check-shim")
                .display(),
            argument = APP_OPEN_PATH_CHECK_ARGUMENT,
            other = inode.wrapping_add(1),
            chosen = chosen.display(),
        );
        let output = run_prepared_shell_script(
            &session,
            &runtime_root,
            &launch_runtime,
            prepared,
            &parameters,
            &script,
        );
        assert!(
            output.status.success(),
            "open-path check test failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn bwrap_open_path_changed_after_the_walk_never_runs_the_app() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-swap");
        let docs = home.join("Documents");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let chosen = docs.join("chosen.txt");
        let secret = docs.join("sibling-secret.txt");
        seeddesk_atomic_file::write(&chosen, b"human-selected-document").unwrap();
        seeddesk_atomic_file::write(&secret, b"private-sibling").unwrap();
        let parameters = BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            chosen.as_os_str().as_bytes().to_vec(),
        )]);
        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared = prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_runtime)
            .unwrap()
            .with_open_path(
                &parameters,
                &session.home,
                None,
                &[],
                seeddesk_core::protected_places::ProtectedPlaces::default,
            )
            .unwrap();
        let marker = prepared.app_data_dir.join("ran");
        let swap = docs.join("swap");
        std::os::unix::fs::symlink(&secret, &swap).unwrap();
        fs::rename(&swap, &chosen).unwrap();
        let script = format!(
            r#"echo ran > "$HOME/ran.new" && mv -- "$HOME/ran.new" "$HOME/ran"; cat "{chosen}""#,
            chosen = chosen.display()
        );
        let output = run_prepared_shell_script(
            &session,
            &runtime_root,
            &launch_runtime,
            prepared,
            &parameters,
            &script,
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "stderr={stderr}");
        assert!(
            stderr.contains(open_path_target::OPEN_PATH_CHANGED),
            "stderr={stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("private-sibling"),
            "the app saw the link's target"
        );
        assert!(!marker.exists(), "the app ran");
    }

    #[test]
    fn a_sandboxed_launchs_caller_is_named_by_the_program_it_runs() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let launch_runtime = temp.path().join("run/launch-name");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let mut metadata = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "notes".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        // SAFETY: geteuid only reads this test's account identity.
        let uid = unsafe { libc::geteuid() };
        let unnamed = prepare_app_sandbox(&metadata, &home, uid, &launch_runtime)
            .unwrap()
            .into_running();
        assert_eq!(unnamed.caller_program(), None);
        let marker = app_sandbox_launch::private_directory(&launch_runtime)
            .unwrap()
            .join(app_sandbox_launch::TRAY);
        assert!(!marker.exists());
        metadata.capabilities.tray = true;
        let named = prepare_app_sandbox(&metadata, &home, uid, &launch_runtime)
            .unwrap()
            .with_program(Path::new("/opt/apps/notes/notes"))
            .into_running();
        assert_eq!(
            named.caller_program().as_deref(),
            Some("/opt/apps/notes/notes")
        );
        assert!(marker.is_file());
        remove_private_directory(&launch_runtime);
    }

    /// A confined caller is verified by its sandbox and never attested as the
    /// host file it runs: a SeedDesk-sandboxed application by its launch, a
    /// Flatpak by its read-only metadata, any other sandbox by nothing.
    #[test]
    fn a_confined_caller_is_never_attested_as_the_host_file_it_runs() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let identity = |context: &str| {
            format!(
                "{}{context}",
                app_sandbox_launch::identity_text("org.example.Flatpak")
            )
        };
        let plain = identity("");
        let online = identity("[Context]\nshared=network;ipc;\n");
        let offline = identity("[Context]\nshared=ipc;\n");
        let start = |identity: Option<&str>| {
            let mut prefix = user_namespace_prefix(Path::new(USER_NAMESPACE_EXEC));
            prefix.push(OsString::from(BUBBLEWRAP_PATH));
            let mut command = Command::new(&prefix[0]);
            command.args(&prefix[1..]);
            command.args([
                "--die-with-parent",
                "--unshare-user",
                "--ro-bind",
                "/usr",
                "/usr",
                "--dev",
                "/dev",
            ]);
            for alias in SYSTEM_ALIASES {
                if let Ok(target) = fs::read_link(alias) {
                    command.arg("--symlink").arg(target).arg(alias);
                } else if Path::new(alias).is_dir() {
                    command.args(["--ro-bind", alias, alias]);
                }
            }
            if identity.is_some() {
                command.args(["--ro-bind-data", "0", FLATPAK_INFO_SANDBOX_PATH]);
                command.stdin(std::process::Stdio::piped());
            } else {
                command.stdin(std::process::Stdio::null());
            }
            // The sandbox shares the host's process IDs, so the shell names
            // the process a service would be asked about.
            command.args([
                "--",
                "/usr/bin/sh",
                "-c",
                "echo $$; exec /usr/bin/sleep infinity",
            ]);
            let mut child = command
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            if let Some(identity) = identity {
                let mut stdin = child.stdin.take().unwrap();
                std::io::Write::write_all(&mut stdin, identity.as_bytes()).unwrap();
            }
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            let pid = line.trim().parse::<u32>().unwrap();
            (child, described_process(pid))
        };
        let sandboxed = ConfinedApplication::Sandboxed {
            application_id: "notes".to_owned(),
            sandbox_id: "org.seeddesk.app.repo.notes_0a1b2c3d4e5f".to_owned(),
        };
        let flatpak = || {
            Some(Box::new(ConfinedApplication::Flatpak {
                application_id: "org.example.Flatpak".to_owned(),
            }))
        };
        // Two Flatpaks one terminal launch hosts are asked about one after
        // the other, and each keeps its own answer.
        for (identity, expected) in [
            (None, VerifiedCaller::default()),
            (
                Some(plain.as_str()),
                VerifiedCaller {
                    installed_program: None,
                    confined_application: flatpak(),
                    network: Some(NetworkCapability::None),
                },
            ),
            (
                Some(online.as_str()),
                VerifiedCaller {
                    installed_program: None,
                    confined_application: flatpak(),
                    network: Some(NetworkCapability::Internet),
                },
            ),
            (
                Some(offline.as_str()),
                VerifiedCaller {
                    installed_program: None,
                    confined_application: flatpak(),
                    network: Some(NetworkCapability::None),
                },
            ),
        ] {
            let (mut child, process) = start(identity);
            let attested = installed_program_file(&process);
            let verified = verified_caller(&process, None);
            let by_launch = verified_caller(&process, Some(sandboxed.clone()));
            child.kill().unwrap();
            child.wait().unwrap();
            assert_eq!(attested, None, "{process:?}");
            assert_eq!(verified, expected, "{process:?}");
            assert_eq!(
                by_launch,
                VerifiedCaller {
                    installed_program: None,
                    confined_application: Some(Box::new(sandboxed.clone())),
                    network: None,
                }
            );
        }
        // An exited caller must count as offline, never as outside every sandbox. Because the
        // sandbox waits for its program, once it exits the program is gone and reaped.
        let (mut child, process) = start(Some(online.as_str()));
        let pid = libc::pid_t::try_from(process.pid).unwrap();
        // SAFETY: the PID is this test's own sandboxed shell, still unreaped.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        child.wait().unwrap();
        assert_eq!(
            verified_caller(&process, None),
            VerifiedCaller {
                installed_program: None,
                confined_application: None,
                network: Some(NetworkCapability::None),
            },
            "{process:?}"
        );
    }

    #[test]
    fn sandbox_policy_mode_and_flatpak_app_id_are_deterministic_and_collision_free() {
        seeddesk_test_seal::seal_test!();
        let default_caps = AppCapabilities::default();
        assert_eq!(
            sandbox_mode(RepositoryTrust::External, &default_caps),
            SandboxMode::Confined
        );
        assert_eq!(
            sandbox_mode(RepositoryTrust::CoDev, &default_caps),
            SandboxMode::Confined
        );
        let host_caps = AppCapabilities {
            host_access: true,
            ..AppCapabilities::default()
        };
        assert_eq!(
            sandbox_mode(RepositoryTrust::External, &host_caps),
            SandboxMode::UnconfinedHost
        );
        assert_eq!(
            sandbox_mode(RepositoryTrust::CoDev, &host_caps),
            SandboxMode::UnconfinedHost
        );
    }

    #[test]
    fn bind_readonly_executable_skips_system_trees_and_binds_external_paths() {
        for system_path in ["/usr/bin/sh", "/usr/bin/python3", "/bin/sh", "/sbin/init"] {
            let mut args = Vec::new();
            bind_readonly_executable(&mut args, Path::new(system_path));
            assert!(
                args.is_empty(),
                "system path {system_path} should rely on /usr mount instead of re-binding: {args:?}"
            );
        }
        let mut args = Vec::new();
        bind_readonly_executable(&mut args, Path::new("/retained/app-demo"));
        assert_eq!(
            args,
            vec![
                OsString::from("--ro-bind"),
                OsString::from("/retained/app-demo"),
                OsString::from("/retained/app-demo"),
            ]
        );
    }

    #[test]
    fn unconfined_host_access_commands_stay_unwrapped_for_both_trust_levels() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-1");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);

        for trust in [RepositoryTrust::External, RepositoryTrust::CoDev] {
            let mut app = base_active_app(Path::new("/retained/app-demo"), true);
            let meta = ApplicationSandboxMetadata {
                repository_name: "sample-repo".to_owned(),
                application_id: "demo-app".to_owned(),
                trust,
                capabilities: AppCapabilities {
                    host_access: true,
                    ..AppCapabilities::default()
                },
            };
            assert_eq!(meta.mode(), SandboxMode::UnconfinedHost);
            assert!(!meta.is_confined());
            app.app_sandbox = Some(meta);
            let command = registered_application_command(
                &app,
                &session,
                &placement,
                &home,
                &BTreeMap::new(),
                ApplicationHalf::Window,
            )
            .unwrap();
            let args: Vec<String> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                command.get_program(),
                OsStr::new("/retained/session-bus-holder")
            );
            assert!(!args.iter().any(|a| a == BUBBLEWRAP_PATH), "{args:?}");
            assert!(!args.iter().any(|a| a == DENY_KEYRING_ARGUMENT), "{args:?}");
        }

        // Default capabilities confine both External and CoDev repository apps.
        for trust in [RepositoryTrust::External, RepositoryTrust::CoDev] {
            let meta = ApplicationSandboxMetadata {
                repository_name: "sample-repo".to_owned(),
                application_id: "demo-app".to_owned(),
                trust,
                capabilities: AppCapabilities::default(),
            };
            assert_eq!(meta.mode(), SandboxMode::Confined);
            assert!(meta.is_confined());
        }
    }

    #[test]
    fn a_sandboxed_launchs_holder_keeps_its_bus_services_endpoints_and_its_program_gets_none() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-holder");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let service_runtime = session.layout.runtime_directory();
        let notify = service_runtime.join(session_control::NOTIFY_SOCKET_NAME);
        let idle = service_runtime.join("idle-inhibit");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        let meta = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared =
            prepare_app_sandbox(&meta, &session.home, session.uid, &launch_runtime).unwrap();
        let mut app = base_active_app(Path::new("/usr/bin/true"), true);
        app.app_sandbox = Some(meta);
        let command = registered_application_command_with_sandbox(
            &app,
            &session,
            &placement,
            &home,
            &BTreeMap::new(),
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .unwrap();

        let environment = command
            .get_envs()
            .map(|(name, value)| (name.to_owned(), value.map(OsStr::to_owned)))
            .collect::<BTreeMap<_, _>>();
        let holder = |name: &str| environment.get(OsStr::new(name)).cloned().flatten();
        assert_eq!(
            holder(session_control::NOTIFY_SOCKET_ENV),
            Some(notify.into_os_string())
        );
        assert_eq!(
            holder(IDLE_INHIBITOR_BROKER_ENV),
            Some(idle.into_os_string())
        );
        assert_eq!(
            holder("PIPEWIRE_RUNTIME_DIR"),
            Some(session.login_runtime_directory().into_os_string())
        );
        for name in [
            APPLICATION_NETWORK_ACCOUNTING_ENV,
            PROCESS_IO_ACCOUNTING_ENV,
            crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV,
        ] {
            assert_eq!(holder(name), None, "the holder was handed {name}");
        }

        let args = command.get_args().collect::<Vec<_>>();
        let bubblewrap_start = args
            .iter()
            .position(|a| *a == BUBBLEWRAP_PATH)
            .expect("the holder starts Bubblewrap");
        let bubblewrap = &args[bubblewrap_start + 1..];
        let options_end = bubblewrap
            .iter()
            .position(|a| *a == "--")
            .expect("Bubblewrap's own separator");
        let unset = bubblewrap[..options_end]
            .windows(2)
            .filter(|pair| pair[0] == "--unsetenv")
            .map(|pair| pair[1])
            .collect::<Vec<_>>();
        for name in WITHHELD_BROKER_ENDPOINTS {
            assert!(
                unset.contains(&OsStr::new(name)),
                "the program inside is handed {name}: {bubblewrap:?}"
            );
        }
    }

    #[test]
    fn an_internet_app_gets_a_network_of_its_own_that_its_holder_connects() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-internet");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        let meta = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities {
                network: NetworkCapability::Internet,
                ..AppCapabilities::default()
            },
        };
        let prepared =
            prepare_app_sandbox(&meta, &session.home, session.uid, &launch_runtime).unwrap();
        let resolver = prepared
            .resolver
            .clone()
            .expect("an internet launch resolves names");
        assert!(resolver.starts_with(&prepared.private_directory));
        assert!(fs::read_to_string(&resolver)
            .unwrap()
            .starts_with(&format!("nameserver {}\n", app_sandbox_launch::NAMESERVER)));

        let mut app = base_active_app(Path::new("/usr/bin/true"), true);
        app.app_sandbox = Some(meta.clone());
        let args: Vec<String> = registered_application_command_with_sandbox(
            &app,
            &session,
            &placement,
            &home,
            &BTreeMap::new(),
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .unwrap()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let sep = args
            .iter()
            .position(|a| a == "--")
            .expect("holder separator");
        assert_eq!(
            args[..sep]
                .iter()
                .filter(|a| *a == SANDBOX_INTERNET_ARGUMENT)
                .count(),
            1,
            "{args:?}"
        );
        let inner = &args[sep + 1..];
        assert!(inner.iter().any(|a| a == "--unshare-net"), "{inner:?}");
        assert!(
            inner.windows(3).any(|window| window[0] == "--ro-bind"
                && window[1] == resolver.to_string_lossy()
                && window[2] == "/etc/resolv.conf"),
            "{inner:?}"
        );

        // Only the holder can connect the network before the program runs.
        let mut direct = base_active_app(Path::new("/usr/bin/true"), false);
        direct.app_sandbox = Some(meta);
        assert!(registered_application_command_with_sandbox(
            &direct,
            &session,
            &placement,
            &home,
            &BTreeMap::new(),
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .is_err());
    }

    #[test]
    fn keyring_capability_controls_session_bus_holder_deny_keyring_and_isolated_bus_dir() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-bus");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);

        for keyring in [false, true] {
            let mut app = base_active_app(Path::new("/usr/bin/true"), true);
            let meta = ApplicationSandboxMetadata {
                repository_name: "third-party".to_owned(),
                application_id: "demo-app".to_owned(),
                trust: RepositoryTrust::External,
                capabilities: AppCapabilities {
                    keyring,
                    ..AppCapabilities::default()
                },
            };
            let prepared =
                prepare_app_sandbox(&meta, &session.home, session.uid, &launch_runtime).unwrap();
            app.app_sandbox = Some(meta);

            for half in [ApplicationHalf::Window, ApplicationHalf::Background] {
                let command = registered_application_command_with_sandbox(
                    &app,
                    &session,
                    &placement,
                    &home,
                    &BTreeMap::new(),
                    half,
                    Some(&prepared),
                )
                .unwrap();
                assert_eq!(
                    command.get_program(),
                    OsStr::new("/retained/session-bus-holder"),
                    "session-bus-holder must remain outer unconfined executable"
                );
                let args: Vec<String> = command
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                let sep = args
                    .iter()
                    .position(|a| a == "--")
                    .expect("holder separator");
                let holder_prefix = &args[..sep];
                let inner_after_sep = &args[sep + 1..];

                let expected_sock = format!(
                    "{SOCKET_DIRECTORY_ARGUMENT_PREFIX}{}",
                    prepared.bus_directory.display()
                );
                assert!(
                    holder_prefix.contains(&expected_sock),
                    "expected isolated launch bus dir in {holder_prefix:?}"
                );
                assert!(
                    !holder_prefix
                        .iter()
                        .any(|a| a == "--socket-directory=/run/user/1000/seeddesk/bus"),
                    "shared host bus directory must be replaced: {holder_prefix:?}"
                );
                assert_eq!(
                    holder_prefix.iter().any(|a| a == DENY_KEYRING_ARGUMENT),
                    !keyring,
                    "keyring={keyring} prefix={holder_prefix:?}"
                );
                assert!(
                    inner_after_sep.iter().any(|a| a == BUBBLEWRAP_PATH),
                    "bwrap must wrap program after session-bus-holder separator: {inner_after_sep:?}"
                );
                // No cooperation, mandatory registration, and the launch's
                // private folder for the bus and its proxy.
                assert!(
                    !holder_prefix
                        .iter()
                        .any(|a| a.starts_with(COOPERATION_REGISTRY_ARGUMENT_PREFIX)),
                    "{holder_prefix:?}"
                );
                for flag in [
                    COOPERATION_DISABLED_ARGUMENT,
                    REQUIRE_BUS_REGISTRATION_ARGUMENT,
                ] {
                    assert_eq!(
                        holder_prefix.iter().filter(|a| *a == flag).count(),
                        1,
                        "{flag} {holder_prefix:?}"
                    );
                }
                assert!(holder_prefix.contains(&format!(
                    "{APP_SANDBOX_ARGUMENT_PREFIX}{}",
                    prepared.private_directory.display()
                )));
                assert!(holder_prefix.contains(
                    &"--sandbox-config-file=/run/user/1000/seeddesk/sandbox-bus.conf".to_owned()
                ));
                let window = |flag: &str, slot: Slot| {
                    inner_after_sep
                        .windows(2)
                        .any(|pair| pair[0] == flag && pair[1] == slot.number().to_string())
                };
                assert!(window("--info-fd", Slot::BWRAP_INFO), "{inner_after_sep:?}");
                assert!(
                    window("--block-fd", Slot::BWRAP_BLOCK),
                    "{inner_after_sep:?}"
                );
            }
            // The identity lives outside everything the sandbox binds.
            assert_eq!(
                prepared.private_directory,
                launch_runtime.with_file_name("launch-bus-sandbox")
            );
            assert_eq!(
                prepared.flatpak_info,
                prepared.private_directory.join("flatpak-info")
            );
            assert!(!prepared.flatpak_info.starts_with(&launch_runtime));
            assert_eq!(
                fs::metadata(&prepared.flatpak_info).unwrap().mode() & 0o777,
                0o400
            );
        }
        remove_private_directory(&launch_runtime);
        assert!(!launch_runtime.with_file_name("launch-bus-sandbox").exists());
    }

    #[test]
    fn bwrap_hides_host_home_provides_rw_private_home_and_ro_appearance_overlay() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-home");
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::create_dir_all(home.join(".config/seeddesk/appearance")).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        seeddesk_atomic_file::write(home.join(".ssh/id_test"), b"SUPER_SECRET_SSH_KEY").unwrap();
        seeddesk_atomic_file::write(
            home.join(".config/seeddesk/app-repository-credentials.json"),
            b"{\"token\":\"secret\"}",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            home.join(".config/seeddesk/appearance/theme.json"),
            b"{\"accent\":\"blue\"}",
        )
        .unwrap();

        let script = r#"
            set -eu
            if [ -e "$HOME/.ssh/id_test" ]; then echo "LEAK_SSH" >&2; exit 10; fi
            if [ -e "$HOME/.config/seeddesk/app-repository-credentials.json" ]; then echo "LEAK_CREDS" >&2; exit 11; fi
            /usr/bin/python3 -c '
import os, pathlib, sys
home = pathlib.Path(os.environ["HOME"])
state_dst = home / "app-state.txt"
state_tmp = state_dst.with_name(state_dst.name + ".new")
state_tmp.write_text("persisted-ok", encoding="utf-8")
state_tmp.replace(state_dst)
theme = (home / ".config/seeddesk/appearance/theme.json").read_text(encoding="utf-8")
assert theme == "{\"accent\":\"blue\"}", f"bad theme: {theme!r}"
try:
    (home / ".config/seeddesk/appearance/tamper.txt").write_text("tamper", encoding="utf-8") # atomic-write: exempt test verifies read-only appearance overlay rejects writes
    sys.stderr.write("WRITABLE_APPEARANCE\n")
    sys.exit(13)
except OSError:
    pass
fp = pathlib.Path("/.flatpak-info").read_text(encoding="utf-8")
assert "[Application]\n" in fp and "name=org.seeddesk.app." in fp, f"bad flatpak-info: {fp!r}"
try:
    with open("/.flatpak-info", "a", encoding="utf-8") as f:
        f.write("x")
    sys.stderr.write("WRITABLE_FLATPAK_INFO\n")
    sys.exit(14)
except OSError:
    pass
# The sandbox may write the launch runtime folder, and the identity is not
# kept there: replacing a file of that name changes nothing it shows.
runtime_info = pathlib.Path(os.environ["XDG_RUNTIME_DIR"]) / "flatpak-info"
forged = runtime_info.with_name("flatpak-info.new")
forged.write_text("[Application]\nname=org.example.Forged\n", encoding="utf-8")
forged.replace(runtime_info)
if pathlib.Path("/.flatpak-info").read_text(encoding="utf-8") != fp:
    sys.stderr.write("FORGED_FLATPAK_INFO\n")
    sys.exit(16)
'
            if [ -n "${SSH_AUTH_SOCK:-}" ]; then echo "LEAK_SSH_AUTH_SOCK" >&2; exit 15; fi
        "#;

        let output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_runtime,
            AppCapabilities::default(),
            &BTreeMap::new(),
            script,
        );
        assert!(
            output.status.success(),
            "sandbox home test failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let persisted = fs::read_to_string(
            home.join(APP_DATA_RELATIVE)
                .join("third-party-apps/demo-app/app-state.txt"),
        )
        .unwrap();
        assert_eq!(persisted, "persisted-ok");
        let identity = fs::read_to_string(
            app_sandbox_launch::private_directory(&launch_runtime)
                .unwrap()
                .join(app_sandbox_launch::IDENTITY),
        )
        .unwrap();
        assert!(
            identity.contains("name=org.seeddesk.app.") && !identity.contains("Forged"),
            "{identity}"
        );

        // Also verify an account-mode executable installed under host `$HOME`
        // remains executable and read-only inside the sandbox while siblings in
        // the same host directory stay hidden.
        let host_app_dir = home.join(".local/share/seeddesk/installed-apps");
        fs::create_dir_all(&host_app_dir).unwrap();
        let host_app_exe = host_app_dir.join("demo-bin");
        let host_app_sibling = host_app_dir.join("sibling-secret");
        seeddesk_atomic_file::write(
            &host_app_exe,
            format!(
                r#"#!/usr/bin/sh
set -eu
if [ -e "{sibling}" ]; then echo LEAK_EXE_SIBLING >&2; exit 16; fi
/usr/bin/python3 -c '
import sys
try:
    with open("{exe}", "a", encoding="utf-8") as f:
        f.write("x")
    sys.stderr.write("WRITABLE_EXE\n")
    sys.exit(17)
except OSError:
    pass
'
printf ok
"#,
                sibling = host_app_sibling.display(),
                exe = host_app_exe.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&host_app_exe, fs::Permissions::from_mode(0o755)).unwrap();
        seeddesk_atomic_file::write(&host_app_sibling, b"do-not-expose").unwrap();

        let launch_under_home = runtime_root.join("launch-under-home");
        fs::create_dir_all(&launch_under_home).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared =
            prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_under_home).unwrap();
        let mut app = base_active_app(&host_app_exe, false);
        app.app_sandbox = Some(metadata);
        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_under_home, &idle, &notify, &net, &io_sock);
        let under_home_output = registered_application_command_with_sandbox(
            &app,
            &session,
            &placement,
            &home,
            &BTreeMap::new(),
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(
            under_home_output.status.success(),
            "home-installed executable failed inside sandbox ({}): stderr={}",
            under_home_output.status,
            String::from_utf8_lossy(&under_home_output.stderr)
        );
        assert_eq!(under_home_output.stdout, b"ok");
    }

    #[test]
    fn bwrap_hides_every_host_socket_and_serves_sound_only_through_the_filter() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let uid = unsafe { libc::geteuid() };
        let runtime_root = temp.path().join("run");
        let user_run = runtime_root.join(format!("user/{uid}"));
        let user_seeddesk = user_run.join("seeddesk");
        let launch_runtime = runtime_root.join("launch-sockets");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(user_seeddesk.join("bus")).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let forbidden_control = user_seeddesk.join("generation-control.sock");
        let forbidden_bus = user_seeddesk.join("bus/other-app.sock");
        seeddesk_atomic_file::write(&forbidden_control, b"forbidden-control").unwrap();
        seeddesk_atomic_file::write(&forbidden_bus, b"forbidden-bus").unwrap();

        // The broker's and the machine's endpoints, each of which serves any
        // caller of this account: none of them reaches the sandbox.
        let hidden_notify = user_seeddesk.join("notify");
        let hidden_idle = user_seeddesk.join("idle-inhibit");
        let hidden_net = user_seeddesk.join("net-acct");
        let hidden_io = user_seeddesk.join("io-acct");
        for path in [&hidden_notify, &hidden_idle, &hidden_net, &hidden_io] {
            seeddesk_atomic_file::write(path, b"ok").unwrap();
        }
        let launch_wayland = launch_runtime.join("wayland-0");
        seeddesk_atomic_file::write(&launch_wayland, b"wayland").unwrap();

        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared = prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_runtime)
            .unwrap()
            .with_sound(&temp.path().join("no-sound-server"))
            .unwrap();
        let sandbox_login_runtime = session.login_runtime_directory();

        // Simulates `xdg-document-portal` in the bus daemon's runtime dir: only
        // `doc/by-app/<app_id>` may appear at `/run/flatpak/doc` and `<launch_runtime>/doc`, and
        // nothing else of the daemon's dir.
        let doc_unfiltered = prepared.daemon_runtime.join("doc/unfiltered-secret.txt");
        let doc_granted = prepared
            .daemon_runtime
            .join("doc/by-app")
            .join(&prepared.app_id)
            .join("doc1/granted.txt");
        fs::create_dir_all(doc_granted.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&doc_unfiltered, b"unfiltered").unwrap();
        seeddesk_atomic_file::write(&doc_granted, b"per-app-granted").unwrap();

        let script = format!(
            r#"
            set -eu
            if [ -e /run/user/{uid}/seeddesk/generation-control.sock ]; then echo "LEAK_GEN_CTRL" >&2; exit 20; fi
            if [ -e "{forbidden_control}" ]; then echo "LEAK_TEST_GEN_CTRL" >&2; exit 21; fi
            if [ -e "{forbidden_bus}" ]; then echo "LEAK_OTHER_BUS" >&2; exit 22; fi
            [ -e "{launch_wayland}" ] || {{ echo "MISSING_WAYLAND" >&2; exit 23; }}
            if [ -e "{hidden_notify}" ]; then echo "LEAK_NOTIFY" >&2; exit 24; fi
            if [ -e "{hidden_idle}" ]; then echo "LEAK_IDLE" >&2; exit 25; fi
            for leak in "{hidden_net}" "{hidden_io}" "{login}/pipewire-0" "{login}/seeddesk-desktop-service" "{login}/seeddesk/process-priority"; do
                if [ -e "$leak" ]; then echo "LEAK_HOST_SOCKET:$leak" >&2; exit 32; fi
            done
            [ -S "{login}/pulse/native" ] || {{ echo "MISSING_SOUND_FILTER" >&2; exit 33; }}
            for name in SEEDDESK_SESSION_CONTROL_NOTIFY SEEDDESK_IDLE_INHIBITOR_SOCKET SEEDDESK_APPLICATION_NETWORK_ACCOUNTING SEEDDESK_PROCESS_IO_ACCOUNTING SEEDDESK_PROCESS_PRIORITY_SOCKET PIPEWIRE_RUNTIME_DIR; do
                if printenv "$name" >/dev/null; then echo "LEAK_ENV:$name" >&2; exit 34; fi
            done
            [ -d "{launch_runtime}/bus" ] || {{ echo "MISSING_PRIVATE_BUS_DIR" >&2; exit 26; }}
            mode="$(stat -c '%a' /run/user/{uid}/seeddesk)"
            [ "$mode" = "700" ] || {{ echo "BAD_SEEDDESK_DIR_MODE:$mode" >&2; exit 27; }}
            [ "$(cat /run/flatpak/doc/doc1/granted.txt)" = "per-app-granted" ] || {{ echo "MISSING_FLATPAK_DOC" >&2; exit 28; }}
            [ "$(cat "{launch_runtime}/doc/doc1/granted.txt")" = "per-app-granted" ] || {{ echo "MISSING_RUNTIME_DOC" >&2; exit 29; }}
            if [ -e "{launch_runtime}/doc/unfiltered-secret.txt" ]; then echo "LEAK_UNFILTERED_DOC" >&2; exit 30; fi
            if [ -e "{private_folder}" ]; then echo "LEAK_PRIVATE_FOLDER" >&2; exit 31; fi
            "#,
            private_folder = prepared.private_directory.display(),
            uid = uid,
            forbidden_control = forbidden_control.display(),
            forbidden_bus = forbidden_bus.display(),
            launch_wayland = launch_wayland.display(),
            hidden_notify = hidden_notify.display(),
            hidden_idle = hidden_idle.display(),
            hidden_net = hidden_net.display(),
            hidden_io = hidden_io.display(),
            login = sandbox_login_runtime.display(),
            launch_runtime = launch_runtime.display(),
        );

        let mut app = base_active_app(Path::new("/usr/bin/sh"), false);
        app.spec.arguments = vec![
            ApplicationValue::Literal {
                text: "-c".to_owned(),
            },
            ApplicationValue::Literal { text: script },
        ];
        app.app_sandbox = Some(metadata);
        let placement = test_surroundings(
            &launch_runtime,
            &hidden_idle,
            &hidden_notify,
            &hidden_net,
            &hidden_io,
        );
        let output = registered_application_command_with_sandbox(
            &app,
            &session,
            &placement,
            &home,
            &BTreeMap::new(),
            ApplicationHalf::Window,
            Some(&prepared),
        )
        .unwrap()
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "selective socket isolation failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn bwrap_network_none_blocks_host_loopback_tcp_and_hides_resolv_conf() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-net-none");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = host_listener.local_addr().unwrap().port();

        let script = format!(
            r#"
            set -eu
            if [ -e /etc/resolv.conf ]; then echo "LEAK_RESOLV_CONF" >&2; exit 30; fi
            /usr/bin/python3 -c '
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.settimeout(1.0)
try:
    s.connect(("127.0.0.1", {port}))
    sys.stderr.write("CONNECTED_TO_HOST_LOOPBACK\n")
    sys.exit(31)
except OSError:
    sys.exit(0)
'
            "#
        );

        let output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_runtime,
            AppCapabilities {
                network: NetworkCapability::None,
                ..AppCapabilities::default()
            },
            &BTreeMap::new(),
            &script,
        );
        drop(host_listener);
        assert!(
            output.status.success(),
            "network=none test failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Tests egress launcher arg parsing/execution and doubles as the in-sandbox launcher
    /// entrypoint (via `SEEDDESK_TEST_EGRESS_SOCKET`) for
    /// `bwrap_network_domains_enforces_allowlist_over_real_egress_bridge`.
    #[test]
    fn egress_launcher_subprocess_entry() {
        if let Some(socket) = std::env::var_os("SEEDDESK_TEST_EGRESS_SOCKET") {
            let program = std::env::var_os("SEEDDESK_TEST_EGRESS_PROGRAM").expect("program");
            let arg1 = std::env::var_os("SEEDDESK_TEST_EGRESS_ARG1").expect("arg1");
            let arg2 = std::env::var_os("SEEDDESK_TEST_EGRESS_ARG2").expect("arg2");
            let code = run_app_egress_launcher(&[
                OsString::from("--socket"),
                socket,
                OsString::from("--"),
                program,
                arg1,
                arg2,
            ]);
            std::process::exit(code);
        }

        seeddesk_test_seal::seal_test!();
        let args = |parts: &[&str]| parts.iter().map(OsString::from).collect::<Vec<_>>();
        let parsed = parse_app_egress_launcher_args(&args(&[
            "--socket",
            "/tmp/egress.sock",
            "--",
            "/usr/bin/true",
            "--flag",
        ]))
        .unwrap();
        assert_eq!(parsed.socket, PathBuf::from("/tmp/egress.sock"));
        assert_eq!(parsed.program, OsString::from("/usr/bin/true"));
        assert_eq!(parsed.args, vec![OsString::from("--flag")]);

        for invalid in [
            &[][..],
            &["--socket", "/tmp/egress.sock"],
            &["--socket", "/tmp/egress.sock", "--"],
            &["--socket", "/tmp/egress.sock", "--", ""],
            &["--", "/usr/bin/true"],
        ] {
            assert!(parse_app_egress_launcher_args(&args(invalid)).is_err());
        }

        let temp = tempfile::tempdir().unwrap();
        let sock = temp.path().join("egress.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let exit_code = run_app_egress_launcher_inner(
            &[
                OsString::from("--socket"),
                sock.as_os_str().to_owned(),
                OsString::from("--"),
                OsString::from("/usr/bin/sh"),
                OsString::from("-c"),
                OsString::from("exit 7"),
            ],
            false,
        )
        .unwrap();
        assert_eq!(exit_code, 7);
    }

    /// Dropping a launch's guard never waits for its proxy: the proxy is
    /// stopped on a thread of its own, here while one of its connections is
    /// still looking a name up, which the test holds until the drop returned.
    #[test]
    fn dropping_a_launch_guard_returns_while_its_proxy_is_still_resolving() {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "dropping a launch guard whose proxy is resolving",
            crate::compositor::headless::HANG_GUARD,
        );
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("egress.sock");
        let (entered, entering) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let resolver: seeddesk_core::egress_proxy::EgressResolver =
            Arc::new(move |_host, _port| {
                let _ = entered.send(());
                let _ = released.lock().unwrap().recv();
                Err(io::Error::other("the lookup was left unanswered"))
            });
        let server = HostEgressServer::start_with_resolver(
            &socket,
            seeddesk_core::egress_proxy::DomainEgressPolicy::allow_only([
                "api.example.test".to_owned()
            ])
            .unwrap(),
            resolver,
            None,
        )
        .unwrap();
        let guard = AppSandboxGuard {
            _egress_server: Some(server),
            _sound_filter: None,
            _open_path: None,
        };
        let mut client = UnixStream::connect(&socket).unwrap();
        client
            .write_all(b"CONNECT api.example.test:443 HTTP/1.1\r\n\r\n")
            .unwrap();
        entering.recv().unwrap();

        drop(guard);
        // Reached only because the drop returned with the lookup still held.
        release.send(()).unwrap();
    }

    #[test]
    fn bwrap_network_domains_enforces_allowlist_over_real_egress_bridge() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-net-domains");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let direct_host_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let direct_port = direct_host_listener.local_addr().unwrap().port();

        let upstream_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr: SocketAddr = upstream_listener.local_addr().unwrap();
        let upstream_stop = Arc::new(AtomicBool::new(false));
        let upstream_stop_flag = Arc::clone(&upstream_stop);
        let upstream_thread = thread::spawn(move || {
            if let Ok((mut stream, _)) = upstream_listener.accept() {
                if upstream_stop_flag.load(Ordering::Acquire) {
                    return;
                }
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                if reader.read_line(&mut line).is_ok() {
                    let _ = stream.write_all(format!("ECHO:{line}").as_bytes());
                    let _ = stream.flush();
                }
            }
        });

        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party-apps".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["api.example.test".to_owned()],
                },
                ..AppCapabilities::default()
            },
        };
        let prepared = prepare_app_sandbox_with_egress_starter(
            &metadata,
            &session.home,
            session.uid,
            &launch_runtime,
            |socket_path, policy| {
                HostEgressServer::start_with_fixed_upstream(
                    socket_path,
                    policy,
                    upstream_addr,
                    None,
                )
            },
        )
        .unwrap();

        // Wrapper script acting as the broker executable inside --lib tests:
        // verifies the exact `--seeddesk-app-egress-launcher --socket <sock> -- <prog> <args>`
        // contract and execs `run_app_egress_launcher` via this test binary.
        let current_test_exe = std::env::current_exe().unwrap();
        let launcher_shim = temp.path().join("seeddesk-egress-shim");
        seeddesk_atomic_file::write(
            &launcher_shim,
            format!(
                "#!/usr/bin/sh\nset -eu\n\
                 {assembly}\
                 [ \"$1\" = \"{APP_EGRESS_LAUNCHER_ARGUMENT}\" ]\n\
                 [ \"$2\" = \"--socket\" ]\n\
                 [ \"$4\" = \"--\" ]\n\
                 sock=\"$3\"\n\
                 shift 4\n\
                 exec env \
                 SEEDDESK_TEST_EGRESS_SOCKET=\"$sock\" \
                 SEEDDESK_TEST_EGRESS_PROGRAM=\"$1\" \
                 SEEDDESK_TEST_EGRESS_ARG1=\"$2\" \
                 SEEDDESK_TEST_EGRESS_ARG2=\"$3\" \
                 \"{}\" --exact compositor::application_sandbox::tests::egress_launcher_subprocess_entry --nocapture\n",
                current_test_exe.display(),
                assembly = home_assembly_shim_branch(&current_test_exe),
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher_shim, fs::Permissions::from_mode(0o755)).unwrap();

        let probe_script = format!(
            r#"
import os, socket, sys
from urllib.parse import urlparse

proxy = os.environ.get("HTTPS_PROXY", "")
assert proxy.startswith("http://127.0.0.1:"), f"bad HTTPS_PROXY: {{proxy!r}}"
for var in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
    assert os.environ.get(var) == proxy, f"{{var}} mismatch"
for var in ("NO_PROXY", "no_proxy"):
    assert os.environ.get(var) == "localhost,127.0.0.1,::1", f"{{var}}={{os.environ.get(var)!r}}"

# 1. Direct raw TCP to host listener must fail inside --unshare-net.
direct = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
direct.settimeout(1.0)
try:
    direct.connect(("127.0.0.1", {direct_port}))
    sys.stderr.write("DIRECT_TCP_SUCCEEDED\n")
    sys.exit(40)
except OSError:
    pass
finally:
    direct.close()

parsed = urlparse(proxy)
proxy_addr = (parsed.hostname, parsed.port)

# 2. Unlisted domain must receive 403 Forbidden.
s_deny = socket.create_connection(proxy_addr, timeout=5.0)
s_deny.sendall(b"CONNECT blocked.example.test:443 HTTP/1.1\r\nHost: blocked.example.test:443\r\n\r\n")
resp_deny = s_deny.recv(4096)
s_deny.close()
assert resp_deny.startswith(b"HTTP/1.1 403 "), f"expected 403, got {{resp_deny!r}}"

# 3. Allowlisted domain must receive 200 Connection Established and relay bytes.
s_allow = socket.create_connection(proxy_addr, timeout=5.0)
s_allow.sendall(b"CONNECT api.example.test:443 HTTP/1.1\r\nHost: api.example.test:443\r\n\r\n")
resp_allow = s_allow.recv(4096)
assert resp_allow.startswith(b"HTTP/1.1 200 "), f"expected 200, got {{resp_allow!r}}"
s_allow.sendall(b"hello-sandbox\n")
echoed = s_allow.recv(4096)
s_allow.close()
assert echoed == b"ECHO:hello-sandbox\n", f"bad echo {{echoed!r}}"
"#
        );

        let mut app = base_active_app(Path::new("/usr/bin/python3"), false);
        app.spec.arguments = vec![
            ApplicationValue::Literal {
                text: "-c".to_owned(),
            },
            ApplicationValue::Literal { text: probe_script },
        ];
        app.app_sandbox = Some(metadata);

        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        let context = SandboxBuildContext {
            broker_executable: &launcher_shim,
            userns_exec: Path::new(USER_NAMESPACE_EXEC),
            sys_hidraw_dir: Path::new("/sys/class/hidraw"),
            dev_root: Path::new("/dev"),
            prepare_home: true,
        };
        let raw_argv = vec![
            OsString::from("-c"),
            OsString::from(match &app.spec.arguments[1] {
                ApplicationValue::Literal { text } => text.clone(),
                _ => unreachable!(),
            }),
        ];
        let (program, mut wrapped_argv) = wrap_command_for_sandbox_with_context(
            &app,
            &session,
            &placement,
            &BTreeMap::new(),
            &prepared,
            Path::new("/usr/bin/python3"),
            &raw_argv,
            &context,
        )
        .unwrap();

        let sep = bwrap_separator(&wrapped_argv);
        wrapped_argv.splice(
            sep..sep,
            [
                OsString::from("--ro-bind"),
                current_test_exe.as_os_str().to_owned(),
                current_test_exe.as_os_str().to_owned(),
            ],
        );

        let output = Command::new(program)
            .args(&wrapped_argv)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        drop(direct_host_listener);
        let stats = prepared.guard._egress_server.as_ref().unwrap().stats();
        let path = prepared.egress_socket.clone().unwrap();
        let mut running = prepared.into_running();
        // The acknowledgement comes after teardown, and retrying with
        // verified local downloads never reopens this launch's proxy.
        for _ in 0..2 {
            let (caller, broker) = rustix::net::socketpair(
                rustix::net::AddressFamily::UNIX,
                rustix::net::SocketType::SEQPACKET,
                rustix::net::SocketFlags::CLOEXEC,
                None,
            )
            .unwrap();
            running.disconnect_domains(broker);
            assert_eq!(
                seeddesk_core::desktop_service::harness_answer(&caller).unwrap(),
                br#"{"version":1,"offline":true}"#
            );
            assert!(!path.exists());
            assert!(std::os::unix::net::UnixStream::connect(&path).is_err());
        }
        drop(running);
        upstream_stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&upstream_addr, Duration::from_secs(1));
        let _ = upstream_thread.join();

        assert!(
            output.status.success(),
            "domain egress proxy bwrap test failed ({}): stdout={}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            stats.allowed, 1,
            "expected 1 allowed CONNECT tunnel: {stats:?}"
        );
        assert_eq!(
            stats.alarmed, 1,
            "expected 1 denied CONNECT tunnel: {stats:?}"
        );
    }

    #[test]
    fn bwrap_enforces_midi_hid_and_mutator_attention_capabilities() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_denied = runtime_root.join("launch-denied");
        let launch_allowed = runtime_root.join("launch-allowed");
        fs::create_dir_all(home.join(MUTATOR_EVENTS_RELATIVE)).unwrap();
        seeddesk_atomic_file::write(
            home.join(MUTATOR_EVENTS_RELATIVE).join("state.json"),
            b"{\"pending\":1}",
        )
        .unwrap();
        fs::create_dir_all(&launch_denied).unwrap();
        fs::create_dir_all(&launch_allowed).unwrap();

        let denied_script = r#"
            set -eu
            if [ -e /dev/snd ]; then echo "LEAK_SND" >&2; exit 50; fi
            if ls /dev/hidraw* >/dev/null 2>&1; then echo "LEAK_HIDRAW" >&2; exit 51; fi
            if [ -e "$HOME/.local/state/seeddesk/mutator-events/state.json" ]; then echo "LEAK_MUTATOR_EVENTS" >&2; exit 52; fi
            if [ -n "${SEEDDESK_ATTENTION_SUBSCRIPTIONS:-}" ]; then echo "LEAK_ATTENTION_ENV" >&2; exit 53; fi
        "#;
        let denied_output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_denied,
            AppCapabilities::default(),
            &BTreeMap::new(),
            denied_script,
        );
        assert!(
            denied_output.status.success(),
            "denied midi/hid/attention test failed ({}): stderr={}",
            denied_output.status,
            String::from_utf8_lossy(&denied_output.stderr)
        );

        let allowed_script = r#"
            set -eu
            [ "${SEEDDESK_ATTENTION_SUBSCRIPTIONS:-}" = "1" ] || { echo "MISSING_ATTENTION_ENV" >&2; exit 54; }
            /usr/bin/python3 -c '
import os, pathlib, sys
events = pathlib.Path(os.environ["HOME"]) / ".local/state/seeddesk/mutator-events"
val = (events / "state.json").read_text(encoding="utf-8")
assert val == "{\"pending\":1}", f"bad mutator events: {val!r}"
try:
    (events / "tamper").write_text("x", encoding="utf-8") # atomic-write: exempt test verifies read-only mutator-events bind rejects writes
    sys.stderr.write("WRITABLE_MUTATOR_EVENTS\n")
    sys.exit(56)
except OSError:
    pass
'
        "#;
        let allowed_output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_allowed,
            AppCapabilities {
                mutator_attention: true,
                ..AppCapabilities::default()
            },
            &BTreeMap::new(),
            allowed_script,
        );
        assert!(
            allowed_output.status.success(),
            "allowed mutator_attention test failed ({}): stderr={}",
            allowed_output.status,
            String::from_utf8_lossy(&allowed_output.stderr)
        );

        let fake_sys = temp.path().join("sys-hidraw");
        fs::create_dir_all(fake_sys.join("hidraw0/device")).unwrap();
        fs::create_dir_all(fake_sys.join("hidraw1/device")).unwrap();
        seeddesk_atomic_file::write(
            fake_sys.join("hidraw0/device/uevent"),
            "HID_ID=0003:00001234:00005678\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            fake_sys.join("hidraw1/device/uevent"),
            "HID_ID=0003:00009999:0000AAAA\n",
        )
        .unwrap();
        // Matching against real /dev (no hidraw0 char device matching fake uevent) returns only real char devices;
        // empty declarations always return empty without touching sysfs.
        assert!(
            matching_hidraw_nodes(&fake_sys, Path::new("/dev"), &[], &BTreeSet::new()).is_empty()
        );
        let light = fs::metadata("/dev/null").unwrap();
        let granted = BTreeSet::from([hardware_state::hid::HidNodeIdentity::of(&light)]);
        assert!(
            granted_hidraw_node(&light, &granted),
            "a vendor-defined light the root service granted is kept"
        );
        assert!(!granted_hidraw_node(&light, &BTreeSet::new()));
        assert!(
            !granted_hidraw_node(&fs::metadata("/dev/zero").unwrap(), &granted),
            "another node of the same declared device is not"
        );
        assert!(
            !granted_hidraw_node(&fs::metadata(temp.path()).unwrap(), &granted),
            "only device nodes are bound"
        );
        let parsed = SessionHidDevice::from_uevent("HID_ID=0003:00001234:00005678\n").unwrap();
        assert_eq!(parsed.vendor, 0x1234);
        assert_eq!(parsed.product, 0x5678);
    }

    #[test]
    fn a_sandboxed_app_gets_the_same_graphics_cards_as_its_x_server() {
        use super::super::application_x_server_sandbox::{
            x_server_sandbox_arguments, XServerSandboxHost,
        };
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        // A machine with an NVIDIA card beside an integrated one, and nodes no
        // graphics driver uses.
        let dev = temp.path().join("dev");
        for directory in ["dri", "snd", "input"] {
            fs::create_dir_all(dev.join(directory)).unwrap();
        }
        for node in [
            "dri/renderD128",
            "dri/card1",
            "nvidia0",
            "nvidia1",
            "nvidiactl",
            "nvidia-modeset",
            "nvidia-uvm",
            "nvidia-uvm-tools",
            "udmabuf",
            "nvme0",
            "hidraw0",
            "video0",
        ] {
            seeddesk_atomic_file::write(dev.join(node), b"").unwrap();
        }

        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-gpu");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        let meta = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared =
            prepare_app_sandbox(&meta, &session.home, session.uid, &launch_runtime).unwrap();
        let mut app = base_active_app(Path::new("/usr/bin/true"), false);
        app.app_sandbox = Some(meta);
        let context = SandboxBuildContext {
            broker_executable: Path::new("/usr/bin/true"),
            userns_exec: Path::new(USER_NAMESPACE_EXEC),
            sys_hidraw_dir: Path::new("/sys/class/hidraw"),
            dev_root: &dev,
            prepare_home: false,
        };
        let (_, app_args) = wrap_command_for_sandbox_with_context(
            &app,
            &session,
            &placement,
            &BTreeMap::new(),
            &prepared,
            Path::new("/usr/bin/true"),
            &[],
            &context,
        )
        .unwrap();

        let system = temp.path().join("system");
        fs::create_dir_all(&system).unwrap();
        let x_args = x_server_sandbox_arguments(
            Path::new("/opt/x/Xwayland"),
            &XServerSandboxHost {
                bubblewrap: Path::new(BUBBLEWRAP_PATH),
                userns_exec: Path::new(USER_NAMESPACE_EXEC),
                dev_root: &dev,
                system_root: &system,
            },
        )
        .unwrap();

        let strings = |args: &[OsString]| {
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let (app_args, x_args) = (strings(&app_args), strings(&x_args));
        let triples = |args: &[String], flags: &[&str]| {
            args.windows(3)
                .filter(|window| flags.contains(&window[0].as_str()))
                .map(|window| (window[1].clone(), window[2].clone()))
                .collect::<BTreeSet<_>>()
        };
        let devices = |args: &[String]| triples(args, &["--dev-bind", "--dev-bind-try"]);
        let expected_devices = [
            "dri/renderD128",
            "udmabuf",
            "nvidiactl",
            "nvidia-modeset",
            "nvidia-uvm",
            "nvidia-uvm-tools",
            "nvidia0",
            "nvidia1",
        ]
        .into_iter()
        .map(|node| (dev.join(node).display().to_string(), format!("/dev/{node}")))
        .collect::<BTreeSet<_>>();
        assert_eq!(
            devices(&app_args),
            expected_devices,
            "a sandboxed app is not given every render and vendor graphics node the machine has: {app_args:?}"
        );
        assert_eq!(
            devices(&app_args),
            devices(&x_args),
            "a sandboxed app and its X server are given different graphics devices"
        );
        let dri_ro_bind = (dev.join("dri").display().to_string(), "/dev/dri".to_owned());
        for (name, args) in [("app", &app_args), ("X server", &x_args)] {
            assert!(
                triples(args, &["--ro-bind"]).contains(&dri_ro_bind),
                "the {name} sandbox did not bind {dri_ro_bind:?} with --ro-bind: {args:?}"
            );
            assert!(
                devices(args)
                    .iter()
                    .all(|(_, destination)| !destination.starts_with("/dev/dri/card")),
                "the {name} sandbox bound a display node with device access: {args:?}"
            );
        }

        let read_only = |args: &[String]| triples(args, &["--ro-bind-try"]);
        for path in ["/etc/vulkan", "/etc/nvidia", "/etc/glvnd", "/sys/class/drm"] {
            let bind = (path.to_owned(), path.to_owned());
            assert!(
                read_only(&app_args).contains(&bind),
                "a sandboxed app cannot read {path}: {app_args:?}"
            );
            assert!(
                read_only(&x_args).contains(&bind),
                "an X server cannot read {path}: {x_args:?}"
            );
        }
        let shared = strings(&gpu_bind_arguments(&dev));
        for (name, args) in [("app", &app_args), ("X server", &x_args)] {
            assert!(
                args.windows(shared.len()).any(|window| window == shared),
                "the {name} sandbox does not take the shared graphics binds: {args:?}"
            );
        }
    }

    #[test]
    fn bwrap_mounts_dri_ro_nodev_and_only_render_nodes_with_device_access() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let dev = temp.path().join("dev");
        fs::create_dir_all(dev.join("dri")).unwrap();
        for node in ["dri/renderD128", "dri/renderD129", "dri/card0", "dri/card1"] {
            seeddesk_atomic_file::write(dev.join(node), b"").unwrap();
        }
        let mut prefix = user_namespace_prefix(Path::new(USER_NAMESPACE_EXEC));
        prefix.push(OsString::from(BUBBLEWRAP_PATH));
        let mut command = Command::new(&prefix[0]);
        command
            .args(&prefix[1..])
            .args(minimal_bwrap_arguments(temp.path()))
            .args(gpu_bind_arguments(&dev))
            .args(["--", "/usr/bin/cat", "/proc/self/mountinfo"]);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "bwrap mountinfo check failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut dri_mounts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for line in stdout.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 6 {
                continue;
            }
            let mount_point = fields[4];
            if mount_point == "/dev/dri" || mount_point.starts_with("/dev/dri/") {
                let options = fields[5].split(',').map(str::to_owned).collect();
                dri_mounts.insert(mount_point.to_owned(), options);
            }
        }
        let dri_options = dri_mounts
            .get("/dev/dri")
            .unwrap_or_else(|| panic!("/dev/dri mount missing from mountinfo:\n{stdout}"));
        assert!(
            dri_options.contains("ro") && dri_options.contains("nodev"),
            "/dev/dri must be mounted ro,nodev; got {dri_options:?}\n{stdout}"
        );
        for render in ["/dev/dri/renderD128", "/dev/dri/renderD129"] {
            let options = dri_mounts
                .get(render)
                .unwrap_or_else(|| panic!("{render} must be a mount of its own:\n{stdout}"));
            assert!(
                !options.contains("ro"),
                "{render} must not be mounted read-only; got {options:?}\n{stdout}"
            );
        }
        for display in ["/dev/dri/card0", "/dev/dri/card1"] {
            assert!(
                !dri_mounts.contains_key(display),
                "display node {display} must not be a mount of its own:\n{stdout}"
            );
        }
    }

    #[test]
    fn a_running_sandbox_s_hid_devices_changed_only_when_its_matching_nodes_differ() {
        let running =
            |hid_devices: Vec<SessionHidDevice>, hid_nodes: Vec<PathBuf>| RunningSandbox {
                inspect_desktop: false,
                control_desktop: false,
                network: NetworkCapability::None,
                offline: Default::default(),
                app_id: "org.seeddesk.Test".to_owned(),
                program: PathBuf::new(),
                hid_devices,
                hid_nodes,
                _guard: AppSandboxGuard {
                    _egress_server: None,
                    _sound_filter: None,
                    _open_path: None,
                },
            };
        let declared = vec![SessionHidDevice {
            vendor: 0x1234,
            product: 0x5678,
        }];
        let given = vec![PathBuf::from("/dev/hidraw3")];
        let standing = running(declared.clone(), given.clone());
        assert!(!hid_nodes_changed(&standing, &given), "nothing moved");
        assert!(hid_nodes_changed(&standing, &[]), "pulled out");
        assert!(
            hid_nodes_changed(
                &standing,
                &[PathBuf::from("/dev/hidraw3"), PathBuf::from("/dev/hidraw7")]
            ),
            "a second one plugged in"
        );
        assert!(
            hid_nodes_changed(
                &running(declared, Vec::new()),
                &[PathBuf::from("/dev/hidraw9")]
            ),
            "plugged in after the launch"
        );
        assert!(
            !hid_nodes_changed(&running(Vec::new(), Vec::new()), &given),
            "a sandbox declaring no HID device is never replaced for one"
        );
    }

    #[test]
    fn bwrap_app_ipc_mounts_only_declared_channels_rw_and_hides_undeclared() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-ipc");
        fs::create_dir_all(home.join(APP_IPC_HOST_RELATIVE).join("undeclared-chan")).unwrap();
        seeddesk_atomic_file::write(
            home.join(APP_IPC_HOST_RELATIVE)
                .join("undeclared-chan/secret.txt"),
            b"do-not-read",
        )
        .unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let expected_ipc_dir = launch_runtime.join(APP_IPC_RUNTIME_DIR_NAME);
        let script = format!(
            r#"
            set -eu
            [ "${{SEEDDESK_APP_IPC_DIR:-}}" = "{expected_ipc_dir}" ] || {{ echo "BAD_IPC_ENV:${{SEEDDESK_APP_IPC_DIR:-}}" >&2; exit 60; }}
            /usr/bin/python3 -c '
import os, pathlib
home = pathlib.Path(os.environ["HOME"])
ipc = pathlib.Path(os.environ["SEEDDESK_APP_IPC_DIR"])
msg_dst = home / ".local/state/declared-chan/msg.txt"
msg_tmp = msg_dst.with_name(msg_dst.name + ".new")
msg_tmp.write_text("ping-ipc", encoding="utf-8")
msg_tmp.replace(msg_dst)
got = (ipc / "declared-chan/msg.txt").read_text(encoding="utf-8")
assert got == "ping-ipc", f"IPC mismatch: {{got!r}}"
assert not (home / ".local/state/undeclared-chan").exists(), "LEAK_UNDECLARED_HOME_IPC"
assert not (ipc / "undeclared-chan").exists(), "LEAK_UNDECLARED_RUNTIME_IPC"
'
            "#,
            expected_ipc_dir = expected_ipc_dir.display()
        );

        let output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_runtime,
            AppCapabilities {
                app_ipc: vec!["declared-chan".to_owned()],
                ..AppCapabilities::default()
            },
            &BTreeMap::new(),
            &script,
        );
        assert!(
            output.status.success(),
            "app_ipc test failed ({}): stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(
                home.join(APP_IPC_HOST_RELATIVE)
                    .join("declared-chan/msg.txt")
            )
            .unwrap(),
            "ping-ipc"
        );
    }

    #[test]
    fn bwrap_open_path_exposes_only_chosen_file_and_hides_siblings() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-open");
        let docs = home.join("Documents");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let chosen = docs.join("chosen.txt");
        let sibling = docs.join("sibling-secret.txt");
        seeddesk_atomic_file::write(&chosen, b"human-selected-document").unwrap();
        seeddesk_atomic_file::write(&sibling, b"private-sibling").unwrap();

        for param_name in [REPOSITORY_APP_OPEN_PATH_PARAMETER, "open_path"] {
            let launch_dir = launch_runtime.join(param_name);
            fs::create_dir_all(&launch_dir).unwrap();
            let params = BTreeMap::from([(
                param_name.to_owned(),
                chosen.as_os_str().as_bytes().to_vec(),
            )]);
            let script = format!(
                r#"
                set -eu
                content="$(cat "{chosen}")"
                [ "$content" = "human-selected-document" ] || {{ echo "BAD_CHOSEN:$content" >&2; exit 70; }}
                if [ -e "{sibling}" ]; then echo "LEAK_SIBLING" >&2; exit 71; fi
                "#,
                chosen = chosen.display(),
                sibling = sibling.display(),
            );
            let output = run_confined_shell_script(
                &home,
                &runtime_root,
                &launch_dir,
                AppCapabilities::default(),
                &params,
                &script,
            );
            assert!(
                output.status.success(),
                "open_path ({param_name}) test failed ({}): stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn file_question_mediation_rewrites_paths_and_fails_closed_on_error() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let existing_file = temp.path().join("notes.txt");
        let existing_dir = temp.path().join("folder");
        let new_save_file = temp.path().join("export.png");
        seeddesk_atomic_file::write(&existing_file, b"hello").unwrap();
        fs::create_dir(&existing_dir).unwrap();

        let chosen = FileQuestionReply::Chosen {
            version: 1,
            files: vec![
                existing_file.as_os_str().as_bytes().to_vec(),
                existing_dir.as_os_str().as_bytes().to_vec(),
                new_save_file.as_os_str().as_bytes().to_vec(),
            ],
            replace: vec![existing_file.as_os_str().as_bytes().to_vec()],
            filter: 2,
        };
        let encoded_chosen = serde_json::to_vec(&chosen).unwrap();
        let inspected = inspect_path_bearing_file_question_reply(&encoded_chosen)
            .expect("Chosen with files must require mediation");
        let mut recorded = Vec::new();
        let mediated_bytes = mediate_file_question_reply_with(inspected, |target| {
            let (is_dir, for_save) = match &target {
                ChosenTarget::Object { directory, .. } => (*directory, false),
                ChosenTarget::Save { .. } => (false, true),
            };
            let name = target.name().unwrap().to_owned();
            recorded.push((name.clone(), is_dir, for_save));
            Ok(Path::new(FLATPAK_DOC_SANDBOX_PATH)
                .join(format!("doc{}", recorded.len()))
                .join(name))
        });
        assert_eq!(
            recorded,
            vec![
                (OsString::from("notes.txt"), false, true),
                (OsString::from("folder"), true, false),
                (OsString::from("export.png"), false, true),
            ]
        );
        let decoded: FileQuestionReply = serde_json::from_slice(&mediated_bytes).unwrap();
        assert_eq!(
            decoded,
            FileQuestionReply::Chosen {
                version: 1,
                files: vec![
                    b"/run/flatpak/doc/doc1/notes.txt".to_vec(),
                    b"/run/flatpak/doc/doc2/folder".to_vec(),
                    b"/run/flatpak/doc/doc3/export.png".to_vec(),
                ],
                replace: vec![b"/run/flatpak/doc/doc1/notes.txt".to_vec()],
                filter: 2,
            }
        );

        let existing_metadata = fs::metadata(&existing_file).unwrap();
        let (device, inode) = (existing_metadata.dev(), existing_metadata.ino());
        let selected = FileQuestionReply::Selected {
            version: 1,
            selection: 42,
            files: vec![existing_file.as_os_str().as_bytes().to_vec()],
            filter: 0,
            receipts: vec![FileQuestionReceipt {
                path: existing_file.as_os_str().as_bytes().to_vec(),
                device,
                inode,
                kind: FileQuestionReceiptKind::File,
            }],
        };
        let mediated_selected = mediate_file_question_reply_with(selected, |target| {
            let ChosenTarget::Object {
                path,
                directory: false,
                ..
            } = target
            else {
                panic!("a selected file is granted as itself, got {target:?}");
            };
            Ok(Path::new(FLATPAK_DOC_SANDBOX_PATH)
                .join("sel99")
                .join(path.file_name().unwrap()))
        });
        let decoded_selected: FileQuestionReply =
            serde_json::from_slice(&mediated_selected).unwrap();
        assert_eq!(
            decoded_selected,
            FileQuestionReply::Selected {
                version: 1,
                selection: 42,
                files: vec![b"/run/flatpak/doc/sel99/notes.txt".to_vec()],
                filter: 0,
                receipts: vec![FileQuestionReceipt {
                    path: b"/run/flatpak/doc/sel99/notes.txt".to_vec(),
                    device,
                    inode,
                    kind: FileQuestionReceiptKind::File,
                }],
            }
        );

        let fail_bytes = mediate_file_question_reply_with(
            FileQuestionReply::Chosen {
                version: 1,
                files: vec![existing_file.as_os_str().as_bytes().to_vec()],
                replace: Vec::new(),
                filter: 0,
            },
            |_target| bail!("simulated Documents portal failure"),
        );
        let decoded_fail: FileQuestionReply = serde_json::from_slice(&fail_bytes).unwrap();
        assert!(
            matches!(
                decoded_fail,
                FileQuestionReply::Unavailable { version: 1, .. }
            ),
            "failed mediation must return Unavailable, got {decoded_fail:?}"
        );
        assert!(
            !String::from_utf8_lossy(&fail_bytes).contains("notes.txt"),
            "fail-closed reply must not leak raw host path"
        );

        let no_bus_bytes = mediate_file_question_reply_over_bus(
            None,
            "org.seeddesk.app.repo.demo_0123456789ab",
            FileQuestionReply::Chosen {
                version: 1,
                files: vec![existing_file.as_os_str().as_bytes().to_vec()],
                replace: Vec::new(),
                filter: 0,
            },
        );
        let decoded_no_bus: FileQuestionReply = serde_json::from_slice(&no_bus_bytes).unwrap();
        assert!(matches!(
            decoded_no_bus,
            FileQuestionReply::Unavailable { version: 1, .. }
        ));

        for passthrough in [
            r#"{"result":"cancelled","version":1}"#,
            r#"{"result":"ready","version":1}"#,
            r#"{"result":"unavailable","version":1,"reason":"closed"}"#,
            r#"{"result":"chose_item","version":1,"place":0,"id":"inbox"}"#,
            r#"{"result":"chosen","version":1,"files":[],"replace":[],"filter":0}"#,
            r#"{"unrelated":"service-reply"}"#,
        ] {
            assert!(
                inspect_path_bearing_file_question_reply(passthrough.as_bytes()).is_none(),
                "should not intercept {passthrough}"
            );
        }
    }

    fn opened_identity(object: &OwnedFd) -> (u64, u64) {
        let stat = rustix::fs::fstat(object).unwrap();
        (stat.st_dev, stat.st_ino)
    }

    fn path_identity(path: &Path) -> (u64, u64) {
        let metadata = fs::metadata(path).unwrap();
        (metadata.dev(), metadata.ino())
    }

    fn raw(path: &Path) -> Vec<u8> {
        path.as_os_str().as_bytes().to_vec()
    }

    #[test]
    fn a_chosen_target_reached_through_a_link_is_refused() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let real = temp.path().join("real");
        fs::create_dir(&real).unwrap();
        let file = real.join("notes.txt");
        seeddesk_atomic_file::write(&file, b"hello").unwrap();
        let linked_folder = temp.path().join("linked-folder");
        std::os::unix::fs::symlink(&real, &linked_folder).unwrap();
        let linked_file = real.join("linked-notes.txt");
        std::os::unix::fs::symlink(&file, &linked_file).unwrap();
        let classify = |path: &Path, replacing: bool| {
            let replace = if replacing {
                vec![raw(path)]
            } else {
                Vec::new()
            };
            classify_chosen_target(path, &replace, &raw(path))
        };

        assert!(matches!(
            classify(&real, false).unwrap(),
            ChosenTarget::Object {
                directory: true,
                ..
            }
        ));
        assert!(matches!(
            classify(&file, false).unwrap(),
            ChosenTarget::Object {
                directory: false,
                ..
            }
        ));
        assert!(matches!(
            classify(&file, true).unwrap(),
            ChosenTarget::Save { .. }
        ));
        assert!(matches!(
            classify(&real.join("new.txt"), false).unwrap(),
            ChosenTarget::Save { .. }
        ));
        for (path, replacing) in [
            (linked_folder.clone(), false),
            (linked_folder.join("notes.txt"), false),
            (linked_folder.join("notes.txt"), true),
            (linked_folder.join("new.txt"), false),
            (linked_file.clone(), false),
            (linked_file.clone(), true),
        ] {
            assert!(
                classify(&path, replacing).is_err(),
                "{} (replacing: {replacing})",
                path.display()
            );
        }
        // A folder is never replaced.
        assert!(classify(&real, true).is_err());
    }

    #[test]
    fn the_grant_receives_the_objects_the_classification_opened() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let folder = temp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let existing = folder.join("notes.txt");
        seeddesk_atomic_file::write(&existing, b"hello").unwrap();
        // Each grant replaces the chosen name before looking at what it was
        // given: what it holds must still be the object classified.
        let grant = |chosen: &Path, replace: &dyn Fn()| {
            let mut granted = Vec::new();
            let reply = FileQuestionReply::Chosen {
                version: 1,
                files: vec![raw(chosen)],
                replace: Vec::new(),
                filter: 0,
            };
            let mediated = mediate_file_question_reply_with(reply, |target| {
                replace();
                granted.push(match &target {
                    ChosenTarget::Object { object, .. } => ("object", opened_identity(object)),
                    ChosenTarget::Save { folder, name, .. } => {
                        assert_eq!(name, "export.png");
                        ("save", opened_identity(folder))
                    }
                });
                Ok(Path::new(FLATPAK_DOC_SANDBOX_PATH)
                    .join("doc")
                    .join(target.name().unwrap()))
            });
            assert!(matches!(
                serde_json::from_slice::<FileQuestionReply>(&mediated).unwrap(),
                FileQuestionReply::Chosen { .. }
            ));
            granted
        };

        let checked_file = path_identity(&existing);
        let granted = grant(&existing, &|| {
            fs::rename(&existing, folder.join("retired.txt")).unwrap();
            seeddesk_atomic_file::write(&existing, b"other").unwrap();
        });
        assert_eq!(granted, [("object", checked_file)]);
        assert_ne!(path_identity(&existing), checked_file);

        let checked_folder = path_identity(&folder);
        let granted = grant(&folder.join("export.png"), &|| {
            fs::rename(&folder, temp.path().join("moved")).unwrap();
            fs::create_dir(&folder).unwrap();
        });
        assert_eq!(granted, [("save", checked_folder)]);
        assert_ne!(path_identity(&folder), checked_folder);
    }

    #[test]
    fn a_selected_receipt_naming_another_object_is_refused() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir_in(fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
        let chosen = temp.path().join("chosen.txt");
        let other = temp.path().join("other.txt");
        seeddesk_atomic_file::write(&chosen, b"chosen").unwrap();
        seeddesk_atomic_file::write(&other, b"other").unwrap();
        let linked = temp.path().join("linked.txt");
        std::os::unix::fs::symlink(&chosen, &linked).unwrap();
        let selected = |path: &Path, identity_of: &Path, kind| {
            let (device, inode) = path_identity(identity_of);
            FileQuestionReply::Selected {
                version: 1,
                selection: 7,
                files: vec![raw(path)],
                filter: 0,
                receipts: vec![FileQuestionReceipt {
                    path: raw(path),
                    device,
                    inode,
                    kind,
                }],
            }
        };
        let mediate = |reply| {
            let mut granted = 0;
            let bytes = mediate_file_question_reply_with(reply, |target| {
                granted += 1;
                Ok(Path::new(FLATPAK_DOC_SANDBOX_PATH)
                    .join("doc")
                    .join(target.name().unwrap()))
            });
            (
                serde_json::from_slice::<FileQuestionReply>(&bytes).unwrap(),
                granted,
            )
        };
        let (reply, granted) = mediate(selected(&chosen, &chosen, FileQuestionReceiptKind::File));
        assert!(matches!(reply, FileQuestionReply::Selected { .. }));
        assert_eq!(granted, 1);
        for refused in [
            selected(&chosen, &other, FileQuestionReceiptKind::File),
            selected(&chosen, &chosen, FileQuestionReceiptKind::Directory),
            selected(&linked, &chosen, FileQuestionReceiptKind::File),
        ] {
            let (reply, granted) = mediate(refused);
            assert!(
                matches!(reply, FileQuestionReply::Unavailable { .. }),
                "{reply:?}"
            );
            assert_eq!(granted, 0);
        }
        // Without a receipt the opened object's own type decides.
        let (reply, granted) = mediate(FileQuestionReply::Selected {
            version: 1,
            selection: 7,
            files: vec![raw(temp.path())],
            filter: 0,
            receipts: Vec::new(),
        });
        assert!(matches!(reply, FileQuestionReply::Selected { .. }));
        assert_eq!(granted, 1);
    }

    #[test]
    fn codev_legacy_data_seeding_runs_once_skips_special_files_preserves_host_and_never_runs_for_external(
    ) {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_ext = runtime_root.join("launch-ext");
        let launch_codev_1 = runtime_root.join("launch-codev-1");
        let launch_codev_2 = runtime_root.join("launch-codev-2");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_ext).unwrap();
        fs::create_dir_all(&launch_codev_1).unwrap();
        fs::create_dir_all(&launch_codev_2).unwrap();
        let session = test_app_session(&home, &runtime_root);

        // Populate conventional host legacy directories for an External app and
        // prove External apps NEVER seed legacy host data or IPC directories.
        let ext_legacy_share = home.join(".local/share/ext-tool");
        let ext_legacy_ipc = home.join(".local/state/ext-chan");
        fs::create_dir_all(&ext_legacy_share).unwrap();
        fs::create_dir_all(&ext_legacy_ipc).unwrap();
        seeddesk_atomic_file::write(ext_legacy_share.join("secret.txt"), b"host-secret").unwrap();
        seeddesk_atomic_file::write(ext_legacy_ipc.join("state.json"), b"host-ipc").unwrap();

        let ext_meta = ApplicationSandboxMetadata {
            repository_name: "third-party-repo".to_owned(),
            application_id: "ext-tool".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities {
                app_ipc: vec!["ext-chan".to_owned()],
                ..AppCapabilities::default()
            },
        };
        let ext_prepared =
            prepare_app_sandbox(&ext_meta, &session.home, session.uid, &launch_ext).unwrap();
        assert!(
            !ext_prepared
                .app_data_dir
                .join(".local/share/ext-tool/secret.txt")
                .exists(),
            "External app must never seed host ~/.local/share/<app_id>"
        );
        assert!(
            !ext_prepared.app_ipc_mounts[0]
                .host_dir
                .join("state.json")
                .exists(),
            "External app must never seed host ~/.local/state/<channel>"
        );

        // Populates all 6 CoDev legacy paths with nested files, exec perms, symlinks, socket, and
        // FIFO, plus a same-named `~/.local/state/<ipc_channel>` dir that must not be copied.
        let outside_secret = temp.path().join("outside-secret.txt");
        seeddesk_atomic_file::write(&outside_secret, b"do-not-follow").unwrap();

        let codev_share = home.join(".local/share/sample-tool");
        let codev_share_prefixed = home.join(".local/share/seeddesk-sample-tool");
        let codev_state = home.join(".local/state/sample-tool");
        let codev_state_prefixed = home.join(".local/state/seeddesk-sample-tool");
        let codev_config = home.join(".config/sample-tool");
        let codev_config_prefixed = home.join(".config/seeddesk-sample-tool");
        for dir in [
            &codev_share,
            &codev_share_prefixed,
            &codev_state,
            &codev_state_prefixed,
            &codev_config,
            &codev_config_prefixed,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::create_dir_all(codev_share.join("nested")).unwrap();
        seeddesk_atomic_file::write(codev_share.join("nested/data.txt"), b"from-share").unwrap();
        let exec_file = codev_share.join("helper.sh");
        seeddesk_atomic_file::write(&exec_file, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&exec_file, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside_secret, codev_share.join("evil-link.txt")).unwrap();
        let _sock = UnixListener::bind(codev_share.join("live.sock")).unwrap();
        let fifo_path = codev_share.join("live.fifo");
        let fifo_c = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo_c` is a valid NUL-terminated path in our temporary fixture.
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);

        seeddesk_atomic_file::write(codev_share_prefixed.join("pref.txt"), b"from-share-pref")
            .unwrap();
        seeddesk_atomic_file::write(codev_state.join("state.txt"), b"from-state").unwrap();
        seeddesk_atomic_file::write(codev_state_prefixed.join("sp.txt"), b"from-state-pref")
            .unwrap();
        seeddesk_atomic_file::write(codev_config.join("cfg.toml"), b"from-config").unwrap();
        seeddesk_atomic_file::write(codev_config_prefixed.join("cp.toml"), b"from-config-pref")
            .unwrap();

        let codev_ipc_legacy = home.join(".local/state/shared-bus");
        fs::create_dir_all(&codev_ipc_legacy).unwrap();
        seeddesk_atomic_file::write(codev_ipc_legacy.join("queue.json"), b"{\"ok\":true}").unwrap();

        let codev_meta = ApplicationSandboxMetadata {
            repository_name: "codev-repo".to_owned(),
            application_id: "sample-tool".to_owned(),
            trust: RepositoryTrust::CoDev,
            capabilities: AppCapabilities {
                app_ipc: vec!["shared-bus".to_owned()],
                ..AppCapabilities::default()
            },
        };
        let prepared_1 =
            prepare_app_sandbox(&codev_meta, &session.home, session.uid, &launch_codev_1).unwrap();
        let data_dir = &prepared_1.app_data_dir;
        assert_eq!(
            fs::read_to_string(data_dir.join(".local/share/sample-tool/nested/data.txt")).unwrap(),
            "from-share"
        );
        assert_eq!(
            fs::metadata(data_dir.join(".local/share/sample-tool/helper.sh"))
                .unwrap()
                .mode()
                & 0o777,
            0o700,
            "owner executable bit preserved and group/other cleared"
        );
        assert!(
            fs::symlink_metadata(data_dir.join(".local/share/sample-tool/evil-link.txt")).is_err(),
            "symlinks must be skipped during legacy seeding"
        );
        assert!(
            fs::symlink_metadata(data_dir.join(".local/share/sample-tool/live.sock")).is_err(),
            "sockets must be skipped during legacy seeding"
        );
        assert!(
            fs::symlink_metadata(data_dir.join(".local/share/sample-tool/live.fifo")).is_err(),
            "FIFOs must be skipped during legacy seeding"
        );
        assert_eq!(
            fs::read_to_string(data_dir.join(".local/share/seeddesk-sample-tool/pref.txt"))
                .unwrap(),
            "from-share-pref"
        );
        assert_eq!(
            fs::read_to_string(data_dir.join(".local/state/sample-tool/state.txt")).unwrap(),
            "from-state"
        );
        assert_eq!(
            fs::read_to_string(data_dir.join(".local/state/seeddesk-sample-tool/sp.txt")).unwrap(),
            "from-state-pref"
        );
        assert_eq!(
            fs::read_to_string(data_dir.join(".config/sample-tool/cfg.toml")).unwrap(),
            "from-config"
        );
        assert_eq!(
            fs::read_to_string(data_dir.join(".config/seeddesk-sample-tool/cp.toml")).unwrap(),
            "from-config-pref"
        );

        let ipc_host = &prepared_1.app_ipc_mounts[0].host_dir;
        assert!(
            fs::read_dir(ipc_host).unwrap().next().is_none(),
            "a co-developed launch copies nothing into an app_ipc channel's folder"
        );

        assert_eq!(
            fs::read_to_string(codev_share.join("nested/data.txt")).unwrap(),
            "from-share"
        );
        assert_eq!(
            fs::read_to_string(codev_ipc_legacy.join("queue.json")).unwrap(),
            "{\"ok\":true}"
        );

        // Mutate both sandbox and host files, then prepare a second launch:
        // its home already exists, so nothing is seeded or overwritten.
        seeddesk_atomic_file::write(
            data_dir.join(".local/share/sample-tool/nested/data.txt"),
            b"updated-in-sandbox",
        )
        .unwrap();
        seeddesk_atomic_file::write(codev_share.join("nested/later-host.txt"), b"new-on-host")
            .unwrap();

        let prepared_2 =
            prepare_app_sandbox(&codev_meta, &session.home, session.uid, &launch_codev_2).unwrap();
        assert_eq!(
            fs::read_to_string(
                prepared_2
                    .app_data_dir
                    .join(".local/share/sample-tool/nested/data.txt")
            )
            .unwrap(),
            "updated-in-sandbox"
        );
        assert!(
            !prepared_2
                .app_data_dir
                .join(".local/share/sample-tool/nested/later-host.txt")
                .exists(),
            "second launch must be a no-op once the home exists"
        );
        // Emptying the home does not make it new again.
        fs::remove_dir_all(prepared_2.app_data_dir.join(".local")).unwrap();
        let launch_codev_3 = runtime_root.join("launch-codev-3");
        fs::create_dir_all(&launch_codev_3).unwrap();
        let prepared_3 =
            prepare_app_sandbox(&codev_meta, &session.home, session.uid, &launch_codev_3).unwrap();
        assert!(
            !prepared_3.app_data_dir.join(".local").exists(),
            "a home that already exists is never seeded, even when empty"
        );
    }

    #[test]
    fn codev_seeding_skips_an_existing_home_and_never_reads_seeddesk_s_own_folders() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        fs::create_dir_all(&home).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let launch = |name: &str| {
            let directory = runtime_root.join(name);
            fs::create_dir_all(&directory).unwrap();
            directory
        };
        let codev = |application_id: &str, app_ipc: &[&str]| ApplicationSandboxMetadata {
            repository_name: "codev-repo".to_owned(),
            application_id: application_id.to_owned(),
            trust: RepositoryTrust::CoDev,
            capabilities: AppCapabilities {
                app_ipc: app_ipc
                    .iter()
                    .map(|channel| (*channel).to_owned())
                    .collect(),
                ..AppCapabilities::default()
            },
        };

        // A home that exists before the app's first sandboxed launch is the
        // app's own and is never added to.
        let earlier = home.join(".local/share/kept-tool");
        fs::create_dir_all(&earlier).unwrap();
        seeddesk_atomic_file::write(earlier.join("data.txt"), b"earlier").unwrap();
        let existing_home = home.join(APP_DATA_RELATIVE).join("codev-repo/kept-tool");
        fs::create_dir_all(&existing_home).unwrap();
        let prepared = prepare_app_sandbox(
            &codev("kept-tool", &[]),
            &session.home,
            session.uid,
            &launch("kept"),
        )
        .unwrap();
        assert_eq!(prepared.app_data_dir, existing_home);
        assert!(!existing_home.join(".local").exists());

        // SeedDesk's own configuration, data and state are never an app's
        // earlier data, whichever app id or channel names them.
        let own = [
            ".config/seeddesk",
            ".local/state/seeddesk",
            ".local/state/seeddesk-lock-cards",
            ".local/state/seeddesk-window-checkpoints",
        ];
        for folder in own {
            fs::create_dir_all(home.join(folder)).unwrap();
            seeddesk_atomic_file::write(home.join(folder).join("own.json"), b"seeddesk").unwrap();
        }
        for (index, application_id) in ["seeddesk", "lock-cards", "window-checkpoints"]
            .into_iter()
            .enumerate()
        {
            let prepared = prepare_app_sandbox(
                &codev(application_id, &[]),
                &session.home,
                session.uid,
                &launch(&format!("own-{index}")),
            )
            .unwrap();
            for folder in own {
                assert!(
                    !prepared.app_data_dir.join(folder).exists(),
                    "{application_id} was seeded from {folder}"
                );
            }
        }
        let prepared = prepare_app_sandbox(
            &codev("channel-tool", &["seeddesk", "seeddesk-lock-cards"]),
            &session.home,
            session.uid,
            &launch("own-channels"),
        )
        .unwrap();
        for mount in &prepared.app_ipc_mounts {
            assert!(
                !mount.host_dir.join("own.json").exists(),
                "channel {} was seeded from SeedDesk's own state",
                mount.channel
            );
        }
        assert!(
            holds_seeddesk_state(&home, &home.join(".local/state")),
            "a folder containing SeedDesk's state is refused too"
        );
        assert!(holds_seeddesk_state(
            &home,
            &home.join(".config/seeddesk/appearance")
        ));
        assert!(!holds_seeddesk_state(
            &home,
            &home.join(".local/state/seeddesk-task-manager")
        ));
    }

    #[test]
    fn bwrap_isolates_per_app_warnings_and_lock_cards_for_codev_and_external() {
        seeddesk_test_seal::seal_test!();
        require_real_bwrap();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_a = runtime_root.join("launch-a");
        let launch_b = runtime_root.join("launch-b");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_a).unwrap();
        fs::create_dir_all(&launch_b).unwrap();

        let session = test_app_session(&home, &runtime_root);
        let meta_a = ApplicationSandboxMetadata {
            repository_name: "codev-repo".to_owned(),
            application_id: "app-alpha".to_owned(),
            trust: RepositoryTrust::CoDev,
            capabilities: AppCapabilities::default(),
        };
        let meta_b = ApplicationSandboxMetadata {
            repository_name: "third-party-repo".to_owned(),
            application_id: "app-beta".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };

        let prepared_a =
            prepare_app_sandbox(&meta_a, &session.home, session.uid, &launch_a).unwrap();
        let prepared_b =
            prepare_app_sandbox(&meta_b, &session.home, session.uid, &launch_b).unwrap();

        seeddesk_atomic_file::write(
            home.join(WARNINGS_HOST_RELATIVE).join("stopwatch.json"),
            b"{\"schema\":1,\"warnings\":[]}",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            home.join(LOCK_CARDS_HOST_RELATIVE).join("stopwatch.json"),
            b"{\"schema\":1}",
        )
        .unwrap();
        // The dismissals live outside both apps' writable folders.
        for (prepared, meta) in [(&prepared_a, &meta_a), (&prepared_b, &meta_b)] {
            assert!(!prepared.dismissals_dir.starts_with(&prepared.warnings_dir));
            assert!(!prepared.dismissals_dir.starts_with(&prepared.app_data_dir));
            assert_eq!(
                prepared.dismissals_dir.parent().unwrap(),
                home.join(WARNINGS_HOST_RELATIVE)
                    .join(WARNINGS_DISMISSED_BY_REPOSITORY_DIR_NAME)
                    .join(&meta.repository_name)
            );
        }
        seeddesk_atomic_file::write(
            prepared_a.dismissals_dir.join("app-alpha.json"),
            b"{\"schema\":1,\"dismissed\":[\"k-alpha\"]}",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            prepared_b.dismissals_dir.join("app-beta.json"),
            b"{\"schema\":1,\"dismissed\":[\"k-beta\"]}",
        )
        .unwrap();

        let idle = runtime_root.join("idle");
        let notify = runtime_root.join("notify");
        let net = runtime_root.join("net");
        let io_sock = runtime_root.join("io");

        let run_app = |meta: &ApplicationSandboxMetadata,
                       prepared: &PreparedAppSandbox,
                       launch_dir: &Path,
                       script: &str| {
            let mut app = base_active_app(Path::new("/usr/bin/sh"), false);
            app.spec.id = meta.application_id.clone();
            app.spec.arguments = vec![
                ApplicationValue::Literal {
                    text: "-c".to_owned(),
                },
                ApplicationValue::Literal {
                    text: script.to_owned(),
                },
            ];
            app.app_sandbox = Some(meta.clone());
            let placement = test_surroundings(launch_dir, &idle, &notify, &net, &io_sock);
            registered_application_command_with_sandbox(
                &app,
                &session,
                &placement,
                &home,
                &BTreeMap::new(),
                ApplicationHalf::Window,
                Some(prepared),
            )
            .unwrap()
            .output()
            .unwrap()
        };

        let script_a = r#"
            set -eu
            if [ -e "$HOME/.local/state/seeddesk/warnings/stopwatch.json" ]; then echo "LEAK_LEGACY_WARN" >&2; exit 80; fi
            if [ -e "$HOME/.local/state/seeddesk/warnings/by-app" ]; then echo "LEAK_BY_APP_WARN" >&2; exit 81; fi
            if [ -e "$HOME/.local/state/seeddesk/warnings/by-repository" ]; then echo "LEAK_BY_REPO_WARN" >&2; exit 85; fi
            if [ -e "$HOME/.local/state/seeddesk/warnings/dismissed/app-beta.json" ]; then echo "LEAK_BETA_DISMISS" >&2; exit 82; fi
            if [ -e "$HOME/.local/state/seeddesk-lock-cards/stopwatch.json" ]; then echo "LEAK_LEGACY_CARD" >&2; exit 83; fi
            if [ -e "$HOME/.local/state/seeddesk-lock-cards/by-app" ]; then echo "LEAK_BY_APP_CARD" >&2; exit 84; fi
            if [ -e "$HOME/.local/state/seeddesk-lock-cards/by-repository" ]; then echo "LEAK_BY_REPO_CARD" >&2; exit 86; fi
            /usr/bin/python3 -c '
import os, pathlib
home = pathlib.Path(os.environ["HOME"])
w = home / ".local/state/seeddesk/warnings"
d = (w / "dismissed/app-alpha.json").read_text(encoding="utf-8")
assert "k-alpha" in d, d
# Only the desktop writes the dismissals: the app can neither change them
# nor replace the folder they are in.
for attempt in (
    lambda: (w / "dismissed/app-alpha.json").write_text("{}", encoding="utf-8"),  # atomic-write: exempt a write the read-only bind must refuse
    lambda: (w / "dismissed/.forged.json").write_text("{}", encoding="utf-8"),  # atomic-write: exempt a write the read-only bind must refuse
    lambda: (w / "dismissed").rename(w / "moved"),
):
    try:
        attempt()
    except OSError:
        pass
    else:
        raise SystemExit("WROTE_DISMISSALS")
tmp = w / ".app-alpha.json.new"
tmp.write_text("{\"schema\":1,\"warnings\":[{\"key\":\"a\",\"title\":\"Alpha\"}]}", encoding="utf-8")
tmp.replace(w / "app-alpha.json")
c = home / ".local/state/seeddesk-lock-cards"
ctmp = c / ".app-alpha.json.new"
ctmp.write_text("{\"schema\":1,\"title\":\"Alpha\",\"content\":{\"kind\":\"status\",\"rows\":[]}}", encoding="utf-8")
ctmp.replace(c / "app-alpha.json")
'
        "#;
        let out_a = run_app(&meta_a, &prepared_a, &launch_a, script_a);
        assert!(
            out_a.status.success(),
            "CoDev app-alpha warnings/lock-cards sandbox failed ({}): stderr={}",
            out_a.status,
            String::from_utf8_lossy(&out_a.stderr)
        );

        let script_b = r#"
            set -eu
            if [ -e "$HOME/.local/state/seeddesk/warnings/app-alpha.json" ]; then echo "LEAK_ALPHA_WARN" >&2; exit 90; fi
            if [ -e "$HOME/.local/state/seeddesk/warnings/dismissed/app-alpha.json" ]; then echo "LEAK_ALPHA_DISMISS" >&2; exit 91; fi
            if [ -e "$HOME/.local/state/seeddesk-lock-cards/app-alpha.json" ]; then echo "LEAK_ALPHA_CARD" >&2; exit 92; fi
            /usr/bin/python3 -c '
import os, pathlib
home = pathlib.Path(os.environ["HOME"])
w = home / ".local/state/seeddesk/warnings"
d = (w / "dismissed/app-beta.json").read_text(encoding="utf-8")
assert "k-beta" in d, d
tmp = w / ".app-beta.json.new"
tmp.write_text("{\"schema\":1,\"warnings\":[{\"key\":\"b\",\"title\":\"Beta\"}]}", encoding="utf-8")
tmp.replace(w / "app-beta.json")
c = home / ".local/state/seeddesk-lock-cards"
ctmp = c / ".app-beta.json.new"
ctmp.write_text("{\"schema\":1,\"title\":\"Beta\",\"content\":{\"kind\":\"status\",\"rows\":[]}}", encoding="utf-8")
ctmp.replace(c / "app-beta.json")
'
        "#;
        let out_b = run_app(&meta_b, &prepared_b, &launch_b, script_b);
        assert!(
            out_b.status.success(),
            "External app-beta warnings/lock-cards sandbox failed ({}): stderr={}",
            out_b.status,
            String::from_utf8_lossy(&out_b.stderr)
        );

        assert!(
            fs::read_to_string(prepared_a.warnings_dir.join("app-alpha.json"))
                .unwrap()
                .contains("Alpha")
        );
        assert!(
            fs::read_to_string(prepared_a.lock_cards_dir.join("app-alpha.json"))
                .unwrap()
                .contains("Alpha")
        );
        assert!(
            fs::read_to_string(prepared_b.warnings_dir.join("app-beta.json"))
                .unwrap()
                .contains("Beta")
        );
        assert!(
            fs::read_to_string(prepared_b.lock_cards_dir.join("app-beta.json"))
                .unwrap()
                .contains("Beta")
        );
        assert!(!prepared_a.warnings_dir.join("app-beta.json").exists());
        assert!(!prepared_b.warnings_dir.join("app-alpha.json").exists());
        assert!(!prepared_a.lock_cards_dir.join("app-beta.json").exists());
        assert!(!prepared_b.lock_cards_dir.join("app-alpha.json").exists());
        assert_eq!(
            fs::read_to_string(prepared_a.dismissals_dir.join("app-alpha.json")).unwrap(),
            "{\"schema\":1,\"dismissed\":[\"k-alpha\"]}",
            "the app could not change the dismissals the desktop wrote"
        );
    }

    #[test]
    fn per_app_warnings_dismissals_and_lock_cards_folders_are_keyed_by_repository_and_refuse_symlinks(
    ) {
        use std::os::unix::fs::{symlink, MetadataExt};

        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let uid = unsafe { libc::geteuid() };

        let warn_a = ensure_private_warnings_by_repository_dir(&home, uid, "a", "x").unwrap();
        let dism_a = ensure_private_dismissals_by_repository_dir(&home, uid, "a", "x").unwrap();
        let card_a = ensure_private_lock_cards_by_repository_dir(&home, uid, "a", "x").unwrap();
        let warn_b = ensure_private_warnings_by_repository_dir(&home, uid, "b", "x").unwrap();
        let dism_b = ensure_private_dismissals_by_repository_dir(&home, uid, "b", "x").unwrap();
        let card_b = ensure_private_lock_cards_by_repository_dir(&home, uid, "b", "x").unwrap();

        assert_eq!(
            warn_a,
            home.join(".local/state/seeddesk/warnings/by-repository/a/x")
        );
        assert_eq!(
            dism_a,
            home.join(".local/state/seeddesk/warnings/dismissed-by-repository/a/x")
        );
        assert_eq!(
            card_a,
            home.join(".local/state/seeddesk-lock-cards/by-repository/a/x")
        );
        assert_eq!(
            warn_b,
            home.join(".local/state/seeddesk/warnings/by-repository/b/x")
        );
        assert_eq!(
            dism_b,
            home.join(".local/state/seeddesk/warnings/dismissed-by-repository/b/x")
        );
        assert_eq!(
            card_b,
            home.join(".local/state/seeddesk-lock-cards/by-repository/b/x")
        );

        let all = [&warn_a, &dism_a, &card_a, &warn_b, &dism_b, &card_b];
        let unique: BTreeSet<&Path> = all.iter().map(|path| path.as_path()).collect();
        assert_eq!(unique.len(), 6);
        for path in all {
            let meta = fs::symlink_metadata(path).unwrap();
            assert!(!meta.file_type().is_symlink() && meta.is_dir());
            assert_eq!(meta.mode() & 0o777, 0o700);
        }

        seeddesk_atomic_file::write(warn_a.join("x.json"), b"{}").unwrap();
        assert!(!warn_b.join("x.json").exists());

        // A symlink at warnings/by-repository/a must fail and create nothing at
        // the link target.
        let temp2 = tempfile::tempdir().unwrap();
        let home2 = temp2.path().join("home");
        let outside = temp2.path().join("outside");
        let by_repo = home2.join(".local/state/seeddesk/warnings/by-repository");
        fs::create_dir_all(&by_repo).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, by_repo.join("a")).unwrap();
        assert!(ensure_private_warnings_by_repository_dir(&home2, uid, "a", "x").is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
    }

    /// A home and the Bubblewrap arguments that show it, with `binds` mounted
    /// after it, for [`prepare_home_mount_points`].
    struct MountPointFixture {
        temp: tempfile::TempDir,
    }

    impl MountPointFixture {
        const HOME: &'static str = "/home/person";

        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            for folder in ["app-home", "source", "elsewhere"] {
                fs::create_dir(temp.path().join(folder)).unwrap();
            }
            seeddesk_atomic_file::write(temp.path().join("file"), b"").unwrap();
            Self { temp }
        }

        fn host(&self, name: &str) -> PathBuf {
            self.temp.path().join(name)
        }

        /// `binds` are options with a host name and a place below the home.
        fn prepare(&self, binds: &[(&str, &str, &str)]) -> Result<()> {
            let mut args = vec![
                OsString::from("--bind"),
                self.host("app-home").into_os_string(),
                OsString::from(Self::HOME),
            ];
            for (option, source, below) in binds {
                args.extend([
                    OsString::from(option),
                    self.host(source).into_os_string(),
                    Path::new(Self::HOME).join(below).into_os_string(),
                ]);
            }
            args.extend(["--", "--unknown"].map(OsString::from));
            prepare_home_mount_points(&args, Path::new(Self::HOME))
        }

        fn entries(&self, name: &str) -> Vec<(String, u32)> {
            fn walk(root: &Path, folder: &Path, found: &mut Vec<(String, u32)>) {
                for entry in fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    let metadata = fs::symlink_metadata(&path).unwrap();
                    found.push((
                        path.strip_prefix(root).unwrap().display().to_string(),
                        metadata.permissions().mode() & 0o7777,
                    ));
                    if metadata.is_dir() {
                        walk(root, &path, found);
                    }
                }
            }
            let root = self.host(name);
            let mut found = Vec::new();
            walk(&root, &root, &mut found);
            found.sort();
            found
        }
    }

    #[test]
    fn a_link_on_the_way_to_a_mount_point_refuses_the_launch() {
        let fixture = MountPointFixture::new();
        fs::create_dir(fixture.host("app-home/.local")).unwrap();
        std::os::unix::fs::symlink(
            fixture.host("elsewhere"),
            fixture.host("app-home/.local/state"),
        )
        .unwrap();
        let error = fixture
            .prepare(&[("--bind", "source", WARNINGS_HOST_RELATIVE)])
            .unwrap_err();
        let unusable = error.downcast_ref::<UnusableMountPoint>().unwrap();
        assert_eq!(
            unusable.refusal("demo-app", fixture.temp.path()),
            "demo-app was not started: its data folder holds a link where SeedDesk places its own folders (.local/state). Remove the link from ~/app-home to start it again."
        );
        assert_eq!(fixture.entries("elsewhere"), [], "nothing at the target");
    }

    #[test]
    fn a_link_at_a_mount_point_itself_refuses_the_launch() {
        for (source, target) in [
            ("source", "elsewhere"),
            ("file", "file"),
            ("file", "absent"),
        ] {
            let fixture = MountPointFixture::new();
            fs::create_dir_all(fixture.host("app-home/.local/state")).unwrap();
            std::os::unix::fs::symlink(
                fixture.host(target),
                fixture.host("app-home").join(LOCK_CARDS_HOST_RELATIVE),
            )
            .unwrap();
            let error = fixture
                .prepare(&[("--bind", source, LOCK_CARDS_HOST_RELATIVE)])
                .unwrap_err();
            let unusable = error.downcast_ref::<UnusableMountPoint>().unwrap();
            assert_eq!(unusable.found, "link");
            assert_eq!(unusable.inside, Path::new(LOCK_CARDS_HOST_RELATIVE));
            assert_eq!(fixture.entries("elsewhere"), []);
            assert!(!fixture.host("absent").exists());
        }
    }

    #[test]
    fn an_entry_of_another_kind_at_a_mount_point_refuses_the_launch() {
        let fixture = MountPointFixture::new();
        fs::create_dir(fixture.host("app-home/folder")).unwrap();
        seeddesk_atomic_file::write(fixture.host("app-home/plain"), b"app").unwrap();
        for (source, below, found) in [
            ("file", "folder", "folder"),
            ("source", "plain", "file"),
            ("source", "plain/below", "file"),
        ] {
            let error = fixture.prepare(&[("--bind", source, below)]).unwrap_err();
            let unusable = error.downcast_ref::<UnusableMountPoint>().unwrap();
            assert_eq!(unusable.found, found, "{below}");
        }
    }

    #[test]
    fn missing_mount_points_are_made_and_existing_ones_left_untouched() {
        let fixture = MountPointFixture::new();
        let binds = [
            ("--bind", "source", ".local/state/seeddesk/warnings"),
            ("--ro-bind", "file", ".local/share/app/program"),
        ];
        fixture.prepare(&binds).unwrap();
        let made = [
            (".local".to_owned(), 0o700),
            (".local/share".to_owned(), 0o700),
            (".local/share/app".to_owned(), 0o700),
            (".local/share/app/program".to_owned(), 0o444),
            (".local/state".to_owned(), 0o700),
            (".local/state/seeddesk".to_owned(), 0o700),
            (".local/state/seeddesk/warnings".to_owned(), 0o700),
        ];
        assert_eq!(fixture.entries("app-home"), made);
        assert_eq!(
            fs::read(fixture.host("app-home/.local/share/app/program")).unwrap(),
            b""
        );

        let kept = MountPointFixture::new();
        fs::create_dir_all(kept.host("app-home/.local/state/seeddesk/warnings")).unwrap();
        fs::create_dir_all(kept.host("app-home/.local/share/app")).unwrap();
        fs::set_permissions(
            kept.host("app-home/.local"),
            fs::Permissions::from_mode(0o750),
        )
        .unwrap();
        seeddesk_atomic_file::write(kept.host("app-home/.local/share/app/program"), b"kept")
            .unwrap();
        let before = kept.entries("app-home");
        kept.prepare(&binds).unwrap();
        assert_eq!(kept.entries("app-home"), before);
        assert_eq!(
            fs::read(kept.host("app-home/.local/share/app/program")).unwrap(),
            b"kept"
        );
    }

    #[test]
    fn an_optional_bind_of_a_missing_source_prepares_nothing() {
        let fixture = MountPointFixture::new();
        fixture
            .prepare(&[("--ro-bind-try", "absent", ".local/state/events")])
            .unwrap();
        assert_eq!(fixture.entries("app-home"), []);
        fixture
            .prepare(&[("--ro-bind", "absent", ".local/state/events")])
            .unwrap_err();
    }

    #[test]
    fn a_mount_point_inside_another_mount_is_walked_in_that_mounts_source() {
        let fixture = MountPointFixture::new();
        fs::create_dir(fixture.host("dismissals")).unwrap();
        let dismissed = format!("{WARNINGS_HOST_RELATIVE}/{WARNINGS_DISMISSED_DIR_NAME}");
        let binds = [
            ("--bind", "source", WARNINGS_HOST_RELATIVE),
            ("--ro-bind", "dismissals", dismissed.as_str()),
        ];
        fixture.prepare(&binds).unwrap();
        assert_eq!(fixture.entries("source"), [("dismissed".to_owned(), 0o700)]);
        assert!(!fixture.host("app-home").join(&dismissed).exists());

        fs::remove_dir(fixture.host("source/dismissed")).unwrap();
        std::os::unix::fs::symlink(fixture.host("elsewhere"), fixture.host("source/dismissed"))
            .unwrap();
        let error = fixture.prepare(&binds).unwrap_err();
        let unusable = error.downcast_ref::<UnusableMountPoint>().unwrap();
        assert_eq!(unusable.inside, Path::new(&dismissed));
        assert_eq!(unusable.folder, fixture.host("source"));
    }

    #[test]
    fn a_mount_point_inside_a_read_only_overlay_is_left_alone() {
        let fixture = MountPointFixture::new();
        fixture
            .prepare(&[
                ("--ro-bind", "source", ".local/share/fonts"),
                ("--ro-bind", "file", ".local/share/fonts/extra/font"),
            ])
            .unwrap();
        assert_eq!(fixture.entries("source"), []);
        assert!(!fixture.host("app-home/.local/share/fonts/extra").exists());
    }

    /// The launch command the broker builds carries the refusal, in both
    /// halves, and makes the missing mount points otherwise.
    #[test]
    fn a_launch_is_refused_when_the_apps_home_holds_a_link_at_a_mount_point() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-link");
        fs::create_dir_all(&launch_runtime).unwrap();
        fs::create_dir(&home).unwrap();
        let session = test_app_session(&home, &runtime_root);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities::default(),
        };
        let prepared =
            prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_runtime).unwrap();
        let mut app = base_active_app(Path::new("/usr/bin/true"), true);
        app.app_sandbox = Some(metadata);
        let [idle, notify, net, io_sock] =
            ["idle", "notify", "net", "io"].map(|name| runtime_root.join(name));
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        let launch = |half| {
            registered_application_command_with_sandbox(
                &app,
                &session,
                &placement,
                &home,
                &BTreeMap::new(),
                half,
                Some(&prepared),
            )
        };
        let state = prepared.app_data_dir.join(".local/state");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(temp.path(), &state).unwrap();
        for half in [ApplicationHalf::Window, ApplicationHalf::Background] {
            assert_eq!(
                launch(half).unwrap_err().to_string(),
                "demo-app was not started: its data folder holds a link where SeedDesk places its own folders (.local/state). Remove the link from ~/.local/share/seeddesk/app-data/third-party/demo-app to start it again."
            );
        }
        fs::remove_file(&state).unwrap();
        launch(ApplicationHalf::Window).unwrap();
        assert!(prepared
            .app_data_dir
            .join(LOCK_CARDS_HOST_RELATIVE)
            .is_dir());
    }

    /// What is prepared is read from the arguments the broker really builds,
    /// so each place below the home is covered whatever an app declares, and
    /// an option this reading does not know stops the launch.
    #[test]
    fn every_mount_point_of_an_app_declaring_everything_is_prepared() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-everything");
        fs::create_dir_all(&launch_runtime).unwrap();
        for folder in READ_ONLY_HOME_OVERLAYS
            .into_iter()
            .chain([MUTATOR_EVENTS_RELATIVE, "Documents"])
        {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        let chosen = home.join("Documents/chosen.txt");
        seeddesk_atomic_file::write(&chosen, b"chosen").unwrap();
        let executable = home.join(".local/share/seeddesk/apps/demo");
        let broker = home.join(".local/share/seeddesk/bin/seeddesk");
        for program in [&executable, &broker] {
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(program, b"").unwrap();
        }
        let session = test_app_session(&home, &runtime_root);
        let parameters = BTreeMap::from([(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            chosen.as_os_str().as_bytes().to_vec(),
        )]);
        let metadata = ApplicationSandboxMetadata {
            repository_name: "third-party".to_owned(),
            application_id: "demo-app".to_owned(),
            trust: RepositoryTrust::External,
            capabilities: AppCapabilities {
                network: NetworkCapability::Internet,
                recording: true,
                midi: true,
                keyring: true,
                mutator_attention: true,
                hid: vec![HidDeviceCapability {
                    vendor: 0x1234,
                    product: 0x5678,
                }],
                app_ipc: vec!["demo-channel".to_owned()],
                ..AppCapabilities::default()
            },
        };
        let prepared = prepare_app_sandbox(&metadata, &session.home, session.uid, &launch_runtime)
            .unwrap()
            .with_open_path(
                &parameters,
                &session.home,
                None,
                &[],
                seeddesk_core::protected_places::ProtectedPlaces::default,
            )
            .unwrap();
        let mut app = base_active_app(&executable, true);
        app.app_sandbox = Some(metadata);
        let [idle, notify, net, io_sock] =
            ["idle", "notify", "net", "io"].map(|name| runtime_root.join(name));
        let placement = test_surroundings(&launch_runtime, &idle, &notify, &net, &io_sock);
        // A user-namespace entry this host has, so the prefix names it.
        let userns_exec = temp.path().join("userns-exec");
        seeddesk_atomic_file::write(&userns_exec, b"#!/usr/bin/sh\nexec \"$@\"\n").unwrap();
        fs::set_permissions(&userns_exec, fs::Permissions::from_mode(0o755)).unwrap();
        let context = SandboxBuildContext {
            broker_executable: &broker,
            userns_exec: &userns_exec,
            sys_hidraw_dir: &temp.path().join("absent"),
            dev_root: &temp.path().join("absent"),
            prepare_home: true,
        };
        let mut args = build_bwrap_arguments(
            &app,
            &session,
            &placement,
            &parameters,
            &prepared,
            &[executable.clone().into_os_string()],
            true,
            &context,
        )
        .unwrap();
        let holder_argv = [
            "--config-file=/run/user/1000/seeddesk/session-bus.conf",
            "--",
        ]
        .map(OsString::from)
        .into_iter()
        .chain([executable.clone().into_os_string()])
        .collect::<Vec<_>>();
        let (_, wrapped) = wrap_command_for_sandbox_with_context(
            &app,
            &session,
            &placement,
            &parameters,
            &prepared,
            Path::new("/retained/session-bus-holder"),
            &holder_argv,
            &context,
        )
        .unwrap();

        // Every bind below the home, independently of the reading the
        // wrapper does, in order.
        let end = args.iter().position(|argument| argument == "--").unwrap();
        let mut expected = Vec::new();
        for bind in args[..end].windows(3) {
            let (option, destination) = (bind[0].to_string_lossy(), Path::new(&bind[2]));
            if !option.contains("bind") || destination == home || !destination.starts_with(&home) {
                continue;
            }
            let dismissed = home
                .join(WARNINGS_HOST_RELATIVE)
                .join(WARNINGS_DISMISSED_DIR_NAME);
            let made = if destination == dismissed {
                prepared.warnings_dir.join(WARNINGS_DISMISSED_DIR_NAME)
            } else {
                prepared
                    .app_data_dir
                    .join(destination.strip_prefix(&home).unwrap())
            };
            let folder = Path::new(&bind[1]).is_dir();
            assert_eq!(
                fs::symlink_metadata(&made)
                    .unwrap_or_else(|error| panic!("{}: {error}", made.display()))
                    .is_dir(),
                folder,
                "{}",
                made.display()
            );
            expected.push(home_assembly::AssemblyEntry {
                kind: if folder {
                    seeddesk_core::mount_assembly::Kind::Folder
                } else {
                    seeddesk_core::mount_assembly::Kind::File
                },
                read_only: option.starts_with("--ro-"),
                source: PathBuf::from(&bind[1]),
                place: destination.strip_prefix(&home).unwrap().to_owned(),
            });
        }
        // The overlays, the program, the broker's check, the events, the
        // channel, the warnings with their dismissals, the lock cards and the
        // opened file.
        assert_eq!(expected.len(), READ_ONLY_HOME_OVERLAYS.len() + 8);

        // The holder starts the assembly through the user-namespace entry,
        // and the assembly holds exactly those binds, onto the home's host
        // folder, then becomes Bubblewrap.
        let holder_separator = wrapped
            .iter()
            .position(|argument| argument == "--")
            .unwrap();
        let started = &wrapped[holder_separator + 1..];
        assert_eq!(
            started[..3],
            [
                userns_exec.as_os_str().to_owned(),
                broker.as_os_str().to_owned(),
                OsString::from(APP_HOME_ASSEMBLY_ARGUMENT),
            ]
        );
        let assembly = home_assembly::parse_app_home_assembly_args(&started[3..]).unwrap();
        assert_eq!(assembly.home, prepared.app_data_dir);
        assert_eq!(assembly.entries, expected);
        assert_eq!(assembly.program, BUBBLEWRAP_PATH);

        // Bubblewrap itself makes nothing below a writable bind's
        // destination: the home, or a writable opened folder. A bind below
        // the home that skips the assembly fails here.
        let bwrap = &assembly.arguments;
        let end = bwrap.iter().position(|argument| argument == "--").unwrap();
        let mut guarded = vec![home.clone()];
        let mut index = 0;
        while index < end {
            let option = &bwrap[index];
            let kind = bwrap_option(option)
                .unwrap_or_else(|| panic!("unknown option {}", option.display()));
            let (count, place, writable) = match kind {
                BwrapOption::Values(count) => (count, None, false),
                BwrapOption::Made(count) => (count, Some(Path::new(&bwrap[index + count])), false),
                BwrapOption::Bind { writable, .. } => {
                    (2, Some(Path::new(&bwrap[index + 2])), writable)
                }
            };
            if let Some(place) = place {
                for folder in &guarded {
                    assert!(
                        place == folder || !place.starts_with(folder),
                        "Bubblewrap's {} makes {} below {}",
                        option.display(),
                        place.display(),
                        folder.display()
                    );
                }
                let opened_folder = prepared
                    .open_path
                    .as_ref()
                    .is_some_and(|target| target.requested == place && target.walked.is_dir());
                if writable && opened_folder {
                    guarded.push(place.to_owned());
                }
            }
            index += 1 + count;
        }
        assert!(bwrap
            .iter()
            .any(|argument| argument == prepared.app_data_dir.as_os_str()));

        args.insert(0, OsString::from("--overlay"));
        prepare_home_mount_points(&args, &session.home).unwrap_err();
        for made in ["--tmpfs", "--dir"] {
            let args = [OsStr::new(made), home.join("x").as_os_str()].map(OsStr::to_owned);
            prepare_home_mount_points(&args, &session.home).unwrap_err();
        }
    }

    #[test]
    fn bwrap_app_sandbox_enforces_kernel_wall_while_allowing_nested_tool_sandbox() {
        seeddesk_test_seal::seal_test!();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime_root = temp.path().join("run");
        let launch_runtime = runtime_root.join("launch-kernel-wall");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&launch_runtime).unwrap();

        let script = format!(
            r#"
            set -eu
            /usr/bin/python3 -I -c '
import ctypes, errno, os, socket

libc = ctypes.CDLL(None, use_errno=True)
syscall = libc.syscall
syscall.restype = ctypes.c_long

def call_errno(nr, *args):
    ctypes.set_errno(0)
    rc = syscall(ctypes.c_long(nr), *[ctypes.c_long(a) for a in args])
    return rc, ctypes.get_errno()

try:
    sock = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
    sock.close()
    raise AssertionError("AF_PACKET unexpectedly succeeded")
except OSError as err:
    assert err.errno == errno.EAFNOSUPPORT, err

# inotify change watches succeed; opening/reading watches are refused with EPERM.
ifd = syscall(ctypes.c_long({sys_inotify_init1}), ctypes.c_long(0x80000))
assert ifd >= 0, ctypes.get_errno()
try:
    watch_dir = os.fsencode(os.environ["HOME"])
    wd, err = call_errno({sys_inotify_add_watch}, ifd, ctypes.cast(ctypes.c_char_p(watch_dir), ctypes.c_void_p).value, 0x000003ce)
    assert wd >= 0, f"change watch failed: errno={{err}}"
    for mask in (0x01, 0x10, 0x20, 0x02 | 0x20):
        rc, err = call_errno({sys_inotify_add_watch}, ifd, ctypes.cast(ctypes.c_char_p(watch_dir), ctypes.c_void_p).value, mask)
        assert (rc, err) == (-1, errno.EPERM), f"mask {{mask:#x}} gave ({{rc}}, {{err}})"
finally:
    os.close(ifd)

# fanotify_init and fcntl(F_NOTIFY) are refused with EPERM before reaching the kernel.
assert call_errno({sys_fanotify_init}, 0xdeadbeef, 0) == (-1, errno.EPERM)
assert call_errno({sys_fcntl}, -1, 1026, 0) == (-1, errno.EPERM)
assert call_errno({sys_fcntl}, -1, 1, 0) == (-1, errno.EBADF)

# fadvise64(POSIX_FADV_DONTNEED) returns 0 as a no-op even on fd -1; other advice reaches the kernel.
assert call_errno({sys_fadvise64}, -1, 0, 0, 4) == (0, 0)
assert call_errno({sys_fadvise64}, -1, 0, 0, 2) == (-1, errno.EBADF)
'
            /usr/bin/unshare --user /usr/bin/true
            set -- --die-with-parent --new-session --unshare-all --cap-drop ALL --ro-bind /usr /usr
            for alias in /bin /lib /lib64; do
                if [ -L "$alias" ]; then
                    set -- "$@" --symlink "$(readlink "$alias")" "$alias"
                elif [ -d "$alias" ]; then
                    set -- "$@" --ro-bind "$alias" "$alias"
                fi
            done
            if [ -e /etc/ld.so.cache ]; then
                set -- "$@" --ro-bind /etc/ld.so.cache /etc/ld.so.cache
            fi
            /usr/bin/bwrap "$@" --proc /proc --dev /dev -- /usr/bin/true
            echo APP_SANDBOX_WALL_OK
        "#,
            sys_inotify_init1 = libc::SYS_inotify_init1,
            sys_inotify_add_watch = libc::SYS_inotify_add_watch,
            sys_fanotify_init = libc::SYS_fanotify_init,
            sys_fcntl = libc::SYS_fcntl,
            sys_fadvise64 = libc::SYS_fadvise64,
        );
        let output = run_confined_shell_script(
            &home,
            &runtime_root,
            &launch_runtime,
            AppCapabilities::default(),
            &BTreeMap::new(),
            &script,
        );
        assert!(
            output.status.success(),
            "status={} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "APP_SANDBOX_WALL_OK\n"
        );
    }
}
