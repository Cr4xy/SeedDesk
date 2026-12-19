//! A program's private session bus, started inside a headless session.
//!
//! Every program SeedDesk launches has a session bus of its own, and the
//! desktop generation says what is on it: it writes the bus's configuration
//! and the service files of its portal, notification service, session
//! manager and keyring bridge into `/run/user/<uid>/seeddesk`, which the seal
//! gives every test a private copy of. A launch's session-bus holder then
//! starts `dbus-daemon` with that configuration. [`HeadlessSession::private_bus`]
//! starts the same daemon with the same configuration, so what a test asks on
//! it is answered by the generation's own services — the generation program
//! itself, activated through its `/proc/<pid>/exe` link — and read by its own
//! tray, media and notification hosts, exactly as a live program's bus is.
//!
//! A bus belongs to a launch, and the launch comes first: the session's launch
//! stub (`launches.rs`) records it where the product would have started its
//! program, and is the one way a headless session has launches. What
//! [`HeadlessSession::private_bus`] adds to a recorded launch is what its
//! session-bus holder would have been: the launch's process, as the broker
//! tracks it; its runtime directory, where the services the bus activates
//! publish their inhibitors and end-session state and where the broker writes
//! its end-session commands; and the broker's idle-inhibitor socket, which the
//! ScreenSaver service the bus activates holds a lease on for as long as a
//! program keeps the session awake. The same first bus publishes the
//! application-to-desktop service relay under the account's own name, where a
//! bus's helpers look for the desktop: a program asking the generation's
//! portal for shortcuts, say, is answered by the desktop through it. When the
//! program asking is the test process itself — a [`BusClient`] — the portal
//! names it as the caller, and the harness names the launch it speaks for as
//! the one whose bus carried the call
//! (`SessionHarness::bus_caller`), since no launch's process tree holds the
//! test. The broker reads and trusts those records
//! and that lease because the publishing process belongs to the launch, as it
//! would for a real one, and they carry the launch's application; the
//! program's windows are the launch's through
//! [`HeadlessSession::connect_launch`].
//!
//! The daemon and everything it activates read the session's clock: the
//! daemon's environment names the harness clock file, and D-Bus activation
//! hands a service the environment of the daemon that started it.
//!
//! Dropping a [`PrivateBus`] retires its reserved process group and reaps its
//! original daemon. The generation services exercised here (portal,
//! notification, session manager and keyring bridge) inherit that group.
//! Installed services which detach into another group need their own lifetime
//! fixture; this primitive does not qualify arbitrary activatable services.
//! Retirement proves custody, not broker exit classification: if custody reaps
//! the daemon before the broker polls its loaned Child, that poll can report
//! WaitFailed. A cleanup watchdog failure remains unresolved and leaves the
//! enclosing seal as a backstop; it never counts as completed retirement.

use super::bus_client::BusClient;
use super::launches::StartedLaunch;
use super::*;
use seeddesk_test_seal::process::Birth;
use std::os::fd::FromRawFd;

const DBUS_DAEMON: &str = "/usr/bin/dbus-daemon";

/// External helpers whose installed processes and document mount belong to
/// VM acceptance. Native chooser cases deliberately run without them.
const DOCUMENT_SERVICES: [&str; 2] = [
    "org.freedesktop.impl.portal.PermissionStore",
    "org.freedesktop.portal.Documents",
];

/// Own the child before reading anything it publishes or acquiring the rest
/// of a launch. No wait authority leaves this guard until registration, so
/// even an exited daemon's unreaped PID still reserves its process-group ID.
pub(super) struct StartingBusProcess {
    child: Option<Child>,
    custody: Option<BusCustody>,
}

impl StartingBusProcess {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        Ok(Self {
            child: Some(command.spawn().context("start private bus process")?),
            custody: None,
        })
    }

    pub(super) fn start(launch: crate::spawner::Prepared<'_>) -> Result<Self> {
        Ok(Self {
            child: Some(launch.spawn().context("start private bus process")?),
            custody: None,
        })
    }

    pub(super) fn child(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("the starting daemon is still owned")
    }

    pub(super) fn reserve_group(&mut self) -> Result<()> {
        ensure!(self.custody.is_none(), "the bus group already has custody");
        self.custody = Some(BusCustody::reserve(self.child().id())?);
        Ok(())
    }

    pub(super) fn transfer(mut self) -> (Child, BusCustody) {
        let child = self
            .child
            .take()
            .expect("the daemon is transferred exactly once");
        let custody = self
            .custody
            .take()
            .expect("a registered bus retains its group");
        (child, custody)
    }

    fn address(&mut self) -> Result<(String, PathBuf)> {
        let address = read_address(self.child())?;
        let socket = PathBuf::from(
            address
                .split(',')
                .find_map(|part| part.strip_prefix("unix:path="))
                .with_context(|| format!("the bus listens at no socket path: {address}"))?,
        );
        Ok((address, socket))
    }
}

impl Drop for StartingBusProcess {
    fn drop(&mut self) {
        if self.custody.is_some() {
            // Custody waits only on the original pidfd. Dropping this unloaned
            // Child afterwards must not perform a second numeric-PID wait.
            drop(self.custody.take());
            return;
        }
        if let Some(mut child) = self.child.take() {
            // SAFETY: this guard exclusively owns the unreaped direct child.
            // If it leads a group, that PID reserves it; if it joined the bus
            // group as its anchor, no other group can reuse its reserved PID.
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct PinnedBusProcess {
    birth: Birth,
    descriptor: OwnedFd,
}

impl PinnedBusProcess {
    fn open(birth: Birth) -> Result<Option<Self>> {
        // SAFETY: pidfd_open reads no caller memory and returns an owned fd.
        let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, birth.pid, 0) };
        if descriptor < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(error.into());
        }
        // SAFETY: pidfd_open returned this new descriptor.
        let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor as i32) };
        let process = Self { birth, descriptor };
        Ok(process.present()?.then_some(process))
    }

    fn present(&self) -> Result<bool> {
        match Birth::read(self.birth.pid) {
            Ok(current) => Ok(current == self.birth),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn kill(&self) -> Result<()> {
        // SAFETY: the descriptor pins the exact process admitted above.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.descriptor.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn reap_if_child(&self) -> Result<()> {
        // SAFETY: waitid initializes this siginfo_t and refers only to this
        // pinned child. ECHILD means the broker already reaped that incarnation.
        let mut information = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_PIDFD,
                self.descriptor.as_raw_fd() as u32,
                &raw mut information,
                libc::WEXITED | libc::WNOHANG,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ECHILD) {
                return Err(error.into());
            }
        }
        Ok(())
    }
}

/// An unreaped group member keeps the original group identity reserved after
/// the broker has reaped its leader. This leaf never lends its wait handle or
/// changes groups; even its zombie keeps that kernel membership until wait.
pub(super) struct BusCustody {
    daemon: PinnedBusProcess,
    anchor: Option<Child>,
    anchor_birth: Birth,
    _anchor_input: UnixStream,
    members: std::collections::BTreeMap<(u32, u64), PinnedBusProcess>,
    retired: bool,
    #[cfg(test)]
    fail_observation_once: bool,
}

impl BusCustody {
    pub(super) fn reserve(pid: u32) -> Result<Self> {
        let daemon = PinnedBusProcess::open(Birth::read(pid)?)?
            .context("the unreaped daemon disappeared before custody")?;
        let (anchor_input, input) = UnixStream::pair()?;
        let mut command = Command::new("/usr/bin/python3");
        command
            .args([
                "-I",
                "-B",
                "-c",
                "import os; os.write(1,b'ready\\n'); os.read(0,1)",
            ])
            .env_clear()
            .process_group(libc::pid_t::try_from(pid)?)
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::piped());
        let mut anchor = StartingBusProcess::spawn(&mut command)?;
        drop(command);
        ensure!(
            read_address(anchor.child())? == "ready",
            "the bus group anchor did not start"
        );
        let anchor_birth = Birth::read(anchor.child().id())?;
        Ok(Self {
            daemon,
            anchor: Some(anchor.child.take().expect("the original anchor is owned")),
            anchor_birth,
            _anchor_input: anchor_input,
            members: Default::default(),
            retired: false,
            #[cfg(test)]
            fail_observation_once: false,
        })
    }

    fn group_members(&mut self) -> Result<Vec<Birth>> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_observation_once) {
            bail!("injected private bus observation failure");
        }
        let mut members = Vec::new();
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let text = match fs::read_to_string(entry.path().join("stat")) {
                Ok(text) => text,
                Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                    continue
                }
                Err(error) => return Err(error.into()),
            };
            let fields = stat_fields(&text).with_context(|| format!("read process {pid} stat"))?;
            let group = stat_group(&fields).with_context(|| format!("read process {pid} pgrp"))?;
            if i64::from(group) == i64::from(self.daemon.birth.pid) {
                let start_ticks = fields
                    .get(19)
                    .context("process stat has no birth")?
                    .parse::<u64>()
                    .with_context(|| format!("read process {pid} starttime"))?;
                ensure!(
                    members.len() < 4096,
                    "the private bus group is unexpectedly large"
                );
                members.push(Birth { pid, start_ticks });
            }
        }
        ensure!(
            members.contains(&self.anchor_birth),
            "the unreaped bus anchor lost its group"
        );
        Ok(members)
    }

    fn cancel_group(&self) -> Result<()> {
        ensure!(
            self.anchor.is_some(),
            "the private bus group reservation was released"
        );
        // SAFETY: the controlled anchor is still our unreaped child. It never
        // changes groups or lends its wait handle, including on observation
        // failure, so the original group number cannot name a later group.
        let result = unsafe { libc::killpg(self.daemon.birth.pid as libc::pid_t, libc::SIGKILL) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn retire(&mut self) -> Result<()> {
        if self.retired {
            return Ok(());
        }
        ensure!(
            self.anchor.is_some(),
            "private bus cleanup previously failed after releasing its anchor"
        );
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let mut failure = None;
        loop {
            // Cancellation does not depend on address, protocol or /proc
            // observations. Preserve errors, but attempt every independent
            // cancellation and wait even when evidence collection fails.
            let _ = remember_cleanup(self.cancel_group(), &mut failure);
            let _ = remember_cleanup(self.daemon.kill(), &mut failure);
            for member in self.members.values() {
                let _ = remember_cleanup(member.kill(), &mut failure);
            }
            let _ = remember_cleanup(self.daemon.reap_if_child(), &mut failure);

            let group = remember_cleanup(self.group_members(), &mut failure);
            if let Some(group) = &group {
                for &birth in group {
                    if birth == self.anchor_birth {
                        continue;
                    }
                    let key = (birth.pid, birth.start_ticks);
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        self.members.entry(key)
                    {
                        if let Some(Some(process)) =
                            remember_cleanup(PinnedBusProcess::open(birth), &mut failure)
                        {
                            entry.insert(process);
                        }
                    }
                }
            }
            let mut members_gone = true;
            for member in self.members.values() {
                members_gone &= remember_cleanup(member.present(), &mut failure) == Some(false);
            }
            let daemon_gone = remember_cleanup(self.daemon.present(), &mut failure) == Some(false);
            if members_gone
                && daemon_gone
                && group.as_deref() == Some(std::slice::from_ref(&self.anchor_birth))
            {
                let anchor = self
                    .anchor
                    .as_mut()
                    .expect("the original group is reserved");
                if let Some(Some(_)) = remember_cleanup(
                    anchor
                        .try_wait()
                        .context("reap the original bus group anchor"),
                    &mut failure,
                ) {
                    drop(self.anchor.take());
                    self.retired = true;
                    return failure.map_or(Ok(()), Err);
                }
            }
            if seeddesk_test_seal::hang_guard::passed(guard) {
                // The group was killed independently of the failed evidence.
                // Reap our anchor if it is already dead; after that no later
                // cleanup may signal by the now-unreserved group number.
                let anchor = self
                    .anchor
                    .as_mut()
                    .expect("the original group is reserved");
                if let Some(Some(_)) = remember_cleanup(
                    anchor
                        .try_wait()
                        .context("reap failed bus custody's anchor"),
                    &mut failure,
                ) {
                    drop(self.anchor.take());
                }
                let error = anyhow::anyhow!("the original private bus tree did not retire");
                return Err(failure.unwrap_or(error));
            }
            std::thread::yield_now();
        }
    }
}

fn remember_cleanup<T>(result: Result<T>, failure: &mut Option<anyhow::Error>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            if failure.is_none() {
                *failure = Some(error);
            }
            None
        }
    }
}

impl Drop for BusCustody {
    fn drop(&mut self) {
        if let Err(error) = self.retire() {
            // A failed observation is never retirement. Keep the original
            // failure on unwind; otherwise fail this test at its cleanup seam.
            if std::thread::panicking() {
                eprintln!("private bus retirement failed: {error:#}");
            } else {
                panic!("private bus retirement failed: {error:#}");
            }
        }
    }
}

pub(super) struct PrivateBus {
    /// The daemon's process, which leads the process group every service it
    /// activates stands in.
    pid: libc::pid_t,
    _custody: BusCustody,
    socket: PathBuf,
    address: String,
    runtime_directory: PathBuf,
    diagnostic_log: Option<PathBuf>,
    /// The far end of the launch's socket-guard listener, held for as long as
    /// the launch is registered.
    _guard_peer: UnixStream,
}

impl PrivateBus {
    /// Reads diagnostics without asking any helper to change its behaviour.
    /// The file belongs to this launch and disappears with its runtime directory.
    pub(super) fn helper_diagnostics(&self) -> String {
        fs::read_to_string(
            self.diagnostic_log
                .as_ref()
                .expect("start this bus with diagnostics enabled"),
        )
        .expect("read this private bus's helper diagnostics")
    }

    pub(super) fn client(&self) -> BusClient {
        BusClient::connect(&self.socket)
    }

    pub(super) fn address(&self) -> &str {
        &self.address
    }

    pub(super) fn runtime_directory(&self) -> &Path {
        &self.runtime_directory
    }

    pub(super) fn process_id(&self) -> libc::pid_t {
        self.pid
    }
}

impl HeadlessSession {
    /// Captures activated helpers' stderr for positive asynchronous-work
    /// observations. Their bus configuration, clock and admission stay ordinary.
    pub(super) fn private_bus_with_diagnostics(&mut self, launch: &StartedLaunch) -> PrivateBus {
        self.try_private_bus_with_diagnostics(launch, false, true, false)
            .unwrap_or_else(|error| panic!("start a private bus with diagnostics: {error:#}"))
    }

    /// Records `launch` (whose private bus must already be started) as sandboxed so the broker
    /// holds it to all sandboxed-app restrictions.
    pub(super) fn confine_launch(&mut self, launch: &StartedLaunch) {
        let instance = DesktopApplicationInstance::Launch {
            serial: launch.serial,
        };
        let child = self
            .runtime
            .application_children
            .iter_mut()
            .find(|child| child.instance == instance)
            .expect("the launch's private bus is started first");
        child.sandbox = Some(
            crate::compositor::application_sandbox::RunningSandbox::for_harness(
                "org.seeddesk.app.harness.confined_000000000000",
                &launch.executable,
            ),
        );
    }

    pub(super) fn private_bus(&mut self, launch: &StartedLaunch) -> PrivateBus {
        self.try_private_bus(launch, false)
            .unwrap_or_else(|error| panic!("start a private session bus: {error:#}"))
    }

    /// Starts a private bus where higher-priority activation entries refuse external document
    /// helpers without altering the generation's config; native FileChooser production paths still
    /// run, while real helpers/FUSE mount stay in VM acceptance.
    pub(super) fn private_bus_without_document_services(
        &mut self,
        launch: &StartedLaunch,
    ) -> PrivateBus {
        use crate::dbus::{Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
        let bus = self.try_private_bus(launch, true).unwrap_or_else(|error| {
            panic!("start a private bus without document helpers: {error:#}")
        });
        let mut client = bus.client();
        for service in DOCUMENT_SERVICES {
            let error = client
                .call(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
                        .with_body(vec![Value::Str(service.to_owned()), Value::Uint32(0)]),
                )
                .expect_err("the document helper must be unavailable in this fixture");
            assert!(
                error
                    .to_string()
                    .contains("org.freedesktop.DBus.Error.Spawn.ChildExited"),
                "{service} did not refuse through its fixture activation entry: {error:#}"
            );
        }
        bus
    }

    fn try_private_bus(
        &mut self,
        launch: &StartedLaunch,
        without_document_services: bool,
    ) -> Result<PrivateBus> {
        self.try_private_bus_with_diagnostics(launch, without_document_services, false, false)
    }

    /// Starts the private bus of a sandboxed launch: its daemon is given what
    /// the holder of a sandboxed launch has (`launch_broker_endpoints`), and
    /// the launch is recorded as sandboxed ([`Self::confine_launch`]).
    pub(super) fn sandboxed_private_bus(&mut self, launch: &StartedLaunch) -> PrivateBus {
        let bus = self
            .try_private_bus_with_diagnostics(launch, false, false, true)
            .unwrap_or_else(|error| panic!("start a sandboxed launch's private bus: {error:#}"));
        self.confine_launch(launch);
        bus
    }

    fn try_private_bus_with_diagnostics(
        &mut self,
        launch: &StartedLaunch,
        without_document_services: bool,
        diagnostics: bool,
        sandboxed: bool,
    ) -> Result<PrivateBus> {
        if let Some(image) = &launch.image_declaration {
            image.ensure_consistent()?;
        }
        ensure!(
            self.launches()
                .iter()
                .filter_map(super::launches::HeadlessLaunch::started)
                .any(|recorded| recorded == launch),
            "a private bus belongs to a launch the session recorded, and {launch:?} is none"
        );
        let serial = launch.serial;
        let instance = DesktopApplicationInstance::Launch { serial };
        ensure!(
            !self
                .runtime
                .application_children
                .iter()
                .any(|child| child.instance == instance),
            "launch {serial} already has its process"
        );
        let uid = self.runtime.application_session.uid;
        // Written by the generation when it became the desktop, in the
        // runtime directory the seal gave this test.
        let configuration = PathBuf::from(format!(
            "/run/user/{uid}/seeddesk/accepted-services/bus.conf"
        ));
        ensure!(
            configuration.is_file(),
            "the desktop generation wrote no session bus configuration at {}",
            configuration.display()
        );
        let notify = self.session_control_notify()?;
        let idle_inhibitor = self.idle_inhibitor_socket()?;
        // The helpers the bus activates — the generation's portal among
        // them — find the desktop under the account's own name, as they do in
        // a live session.
        if self.account_relay.is_none() {
            self.account_relay = Some(AccountRelay::start(&self.event_loop, uid)?);
        }
        // Restarted sessions reuse launch serials; remove any leftover dir since this launch has no
        // process yet.
        let stale = self
            .runtime
            .application_runtime_root
            .join(application_runtime_directory_name(
                &launch.application_id,
                serial,
            ));
        if stale.exists() {
            remove_application_runtime_directory(&stale);
        }
        let runtime_directory = create_application_runtime_directory(
            &self.runtime.application_runtime_root,
            &launch.application_id,
            serial,
            &self.runtime.application_session,
        )?;

        let configuration = if without_document_services {
            bus_configuration_without_document_services(&runtime_directory, &configuration)?
        } else {
            configuration
        };

        let application_image = Arc::new(File::open(DBUS_DAEMON)?);
        let service_relay_image = self.runtime.accepted_service_relay_image()?;
        let mut command = Command::new(DBUS_DAEMON);
        command
            .arg("--nofork")
            .arg("--nopidfile")
            .arg("--print-address=1")
            .arg(format!("--config-file={}", configuration.display()))
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        // Matches a launched program holder's bus environment: the generation's homes and clock,
        // the launch's runtime directory, and the broker's notification and idle-inhibitor
        // endpoints passed by the daemon to activated services.
        self.runtime
            .application_session
            .harness
            .as_ref()
            .expect("a headless session's application session carries its harness")
            .generation_environment(&mut command);
        command.env("XDG_RUNTIME_DIR", &runtime_directory);
        let placement = LaunchSurroundings {
            background_work_available: false,
            gpu_environment: &[],
            runtime_directory: &runtime_directory,
            wayland_display: Path::new(""),
            session_control_notify: &notify,
            idle_inhibitor_socket: &idle_inhibitor,
            application_network_accounting: Path::new(""),
            process_io_accounting: Path::new(""),
            x_display: None,
            x_input_method: false,
            input_method_environment: &[],
            activation_token: None,
        };
        for (name, value) in launch_broker_endpoints(
            &placement,
            &self.runtime.application_session.login_runtime_directory(),
            sandboxed,
        ) {
            if name == crate::session_control::NOTIFY_SOCKET_ENV
                || name == IDLE_INHIBITOR_BROKER_ENV
            {
                command.env(name, value);
            }
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let diagnostic_log =
            diagnostics.then(|| runtime_directory.join("bus-helper-diagnostics.log"));
        if let Some(path) = &diagnostic_log {
            command.stderr(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .context("capture private-bus helper diagnostics")?,
            );
        }
        command.process_group(0);
        // SAFETY: after fork and before exec this calls only prctl, which
        // touches no state shared with the parent.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut starting = StartingBusProcess::spawn(&mut command)?;
        drop(command);
        starting.reserve_group()?;
        let pid = libc::pid_t::try_from(starting.child().id()).context("a daemon process ID")?;
        let (address, socket) = starting.address()?;

        let (guard_listener, guard_peer) = UnixStream::pair()?;
        let socket_guard = ApplicationSocketGuard::start(
            OwnedFd::from(guard_listener),
            &launch.application_id,
            None,
        )?;
        let executable = application_image.metadata()?;
        let workspace = LaunchWorkspace::headless(runtime_directory.clone())?;
        let (child, custody) = starting.transfer();
        self.runtime.application_children.push(ApplicationChild {
            output: None,
            person_chosen_path: None,
            image_declaration: launch.image_declaration.clone(),
            relay_launcher: false,
            service_context: launch.service_context.clone(),
            application_id: launch.application_id.clone(),
            instance,
            launch_context: launch.launch_context,
            clipboard_without_focus: launch.clipboard_without_focus,
            desktop_tools: launch.desktop_tools,
            registry_directory: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            x_display: None,
            runtime_directory: runtime_directory.clone(),
            workspace,
            session_control: Vec::new(),
            socket_guard,
            child: child.into(),
            build_id: None,
            started: crate::clock::behaviour(),
            process_start_ticks: process_start_ticks(child_pid(pid)).ok(),
            launcher_image: application_image.clone(),
            application_image,
            service_relay_image,
            executable_device: executable.dev(),
            executable_inode: executable.ino(),
            half: ApplicationHalf::Window,
            sandbox: None,
            // Headless sessions record no crash incidents, so this decides nothing.
            external_repository: false,
        });
        Ok(PrivateBus {
            pid,
            _custody: custody,
            socket,
            address,
            runtime_directory,
            diagnostic_log,
            _guard_peer: guard_peer,
        })
    }

    /// Lazily opens the broker's session-control notify endpoint on the first private bus request
    /// (live sessions open it at startup in the service runtime directory).
    fn session_control_notify(&mut self) -> Result<PathBuf> {
        if !self
            .runtime
            .application_session_control_notify
            .as_os_str()
            .is_empty()
        {
            return Ok(self.runtime.application_session_control_notify.clone());
        }
        let path = insert_application_session_control_source_at(
            &mut self.event_loop,
            self.runtime.application_session.uid,
            self.directory
                .path()
                .join("runtime")
                .join(crate::session_control::NOTIFY_SOCKET_NAME),
        )?;
        self.runtime
            .application_session_control_notify
            .clone_from(&path);
        Ok(path)
    }

    /// Lazily opens the broker's idle-inhibitor socket (used by ScreenSaver leases) with the same
    /// listener and admission as a live session, which opens it at startup.
    fn idle_inhibitor_socket(&mut self) -> Result<PathBuf> {
        if !self
            .runtime
            .application_idle_inhibitor_socket
            .as_os_str()
            .is_empty()
        {
            return Ok(self.runtime.application_idle_inhibitor_socket.clone());
        }
        let path = self.directory.path().join("runtime").join("idle-inhibit");
        insert_application_idle_inhibitor_source(
            &mut self.event_loop,
            &path,
            self.runtime.application_session.uid,
        )?;
        self.runtime
            .application_idle_inhibitor_socket
            .clone_from(&path);
        Ok(path)
    }

    pub(super) fn private_bus_registered(&self, bus: &PrivateBus) -> bool {
        self.runtime
            .application_children
            .iter()
            .any(|launch| launch.child.id() == child_pid(bus.pid))
    }
}

/// Includes the generation's complete bus configuration after this fixture's
/// two unavailable services. Earlier service directories take precedence;
/// nothing is overwritten in the generation's live service directory.
fn bus_configuration_without_document_services(
    directory: &Path,
    generation_configuration: &Path,
) -> Result<PathBuf> {
    let services = directory.join("unavailable-document-services");
    fs::create_dir(&services).context("prepare unavailable document helpers")?;
    for service in DOCUMENT_SERVICES {
        seeddesk_atomic_file::write(
            services.join(format!("{service}.service")),
            format!("[D-BUS Service]\nName={service}\nExec=/bin/false\n"),
        )
        .context("declare an unavailable document helper")?;
    }
    let configuration = directory.join("bus-without-document-services.conf");
    seeddesk_atomic_file::write(
        &configuration,
        format!(
            "<busconfig>\n  <servicedir>{}</servicedir>\n  <include>{}</include>\n</busconfig>\n",
            services.display(),
            generation_configuration.display()
        ),
    )
    .context("include the generation bus configuration without document helpers")?;
    Ok(configuration)
}

pub(super) fn start_with_a_terminal() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .application(super::launches::StandIn::seedterm()),
    )
}

pub(super) fn launch_terminal(session: &mut HeadlessSession) -> StartedLaunch {
    let before = session.launches().len();
    session.chord(&[keys::LEFT_META], keys::Q);
    let launches = &session.launches()[before..];
    match launches {
        [super::launches::HeadlessLaunch::Started(launch)]
            if launch.application_id == "seedterm" =>
        {
            launch.clone()
        }
        other => panic!("Super+Q launched {other:?}, not the terminal"),
    }
}

fn child_pid(pid: libc::pid_t) -> u32 {
    u32::try_from(pid).expect("a process ID is positive")
}

pub(super) fn read_address(child: &mut Child) -> Result<String> {
    let stdout = child
        .stdout
        .take()
        .context("the daemon was given no address stream")?;
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    let mut line = Vec::new();
    let mut stdout = stdout;
    loop {
        let mut watched = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one descriptor this function holds, for the call.
        let ready = unsafe { libc::poll(&raw mut watched, 1, 10) };
        if ready > 0 {
            let mut byte = [0_u8; 1];
            match stdout.read(&mut byte) {
                Ok(0) => bail!(
                    "dbus-daemon exited before it printed its address: {}",
                    String::from_utf8_lossy(&line)
                ),
                Ok(_) if byte[0] == b'\n' => {
                    return String::from_utf8(line).context("the bus address is not text");
                }
                Ok(_) => line.push(byte[0]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("read the bus address"),
            }
        }
        ensure!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "dbus-daemon never printed its address"
        );
    }
}

fn stat_fields(text: &str) -> Result<Vec<&str>> {
    Ok(text
        .rsplit_once(')')
        .context("process stat has no command")?
        .1
        .split_whitespace()
        .collect())
}

fn stat_group(fields: &[&str]) -> Result<libc::pid_t> {
    // Linux can publish -1 when the task's signal state has disappeared.
    // It is no member of our positive group, not a malformed unsigned PID.
    let text = fields.get(2).context("process stat has no pgrp field")?;
    let group = text
        .parse::<libc::pid_t>()
        .context("invalid signed pgrp field")?;
    ensure!(
        group >= -1 && group.to_string() == *text,
        "invalid pgrp field"
    );
    Ok(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::{Message, Value};

    #[test]
    fn a_disappearing_task_has_a_signed_group_without_hiding_malformed_fields() {
        seeddesk_test_seal::seal_test!();
        let original = fs::read_to_string("/proc/self/stat").unwrap();
        let mut fields = stat_fields(&original).unwrap();
        assert_eq!(stat_group(&fields).unwrap(), unsafe { libc::getpgrp() });
        fields[2] = "-1";
        assert_eq!(stat_group(&fields).unwrap(), -1);
        fields[2] = "0";
        assert_eq!(stat_group(&fields).unwrap(), 0);
        for invalid in ["-2", "1.0", "+1", "01", "", "2147483648"] {
            fields[2] = invalid;
            assert!(stat_group(&fields).is_err(), "accepted {invalid:?}");
        }
        assert!(stat_group(&fields[..2]).is_err());
        assert!(stat_fields("no command boundary").is_err());
    }

    #[test]
    fn a_daemon_with_an_unusable_address_is_retired_before_admission_returns() {
        seeddesk_test_seal::seal_test!();
        let mut command = Command::new(DBUS_DAEMON);
        command
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!(
                "--address=unix:abstract=seeddesk-unusable-{}",
                uuid::Uuid::new_v4()
            ))
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut starting = StartingBusProcess::spawn(&mut command).unwrap();
        drop(command);
        starting.reserve_group().unwrap();
        let birth = PinnedBusProcess::open(Birth::read(starting.child().id()).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            starting.address().is_err(),
            "a non-filesystem address was admitted"
        );
        assert!(
            birth.present().unwrap(),
            "the real daemon never reached its address publication"
        );
        drop(starting);
        assert!(
            !birth.present().unwrap(),
            "address failure abandoned its daemon"
        );
    }

    #[test]
    fn failed_post_address_setup_still_reaps_the_original_daemon() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let mut command = Command::new(DBUS_DAEMON);
        command
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!(
                "--address=unix:path={}/seeddesk-starting-daemon",
                directory.path().display()
            ))
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut starting = StartingBusProcess::spawn(&mut command).unwrap();
        drop(command);
        starting.reserve_group().unwrap();
        let birth = PinnedBusProcess::open(Birth::read(starting.child().id()).unwrap())
            .unwrap()
            .unwrap();
        let failed_setup = (|| -> Result<()> {
            let (_address, socket) = starting.address()?;
            assert!(
                socket.exists(),
                "the original daemon has not bound its socket"
            );
            let _missing = fs::File::open(directory.path().join("missing-registration-resource"))?;
            Ok(())
        })();
        assert!(failed_setup.is_err());
        drop(starting);
        assert!(
            !birth.present().unwrap(),
            "later registration failure abandoned its daemon"
        );
    }

    const HELD_SERVICE: &str = "a.seeddesk.HeldPrivateBusService";
    const HELD_HELPER: &str = "compositor::headless::private_bus::tests::held_service_helper";
    const HELD_CONTROL: &str = "SEEDDESK_HELD_BUS_CONTROL";

    fn bounded_stream(stream: &UnixStream) {
        stream
            .set_read_timeout(Some(
                seeddesk_test_seal::hang_guard::deadline(HANG_GUARD)
                    .saturating_duration_since(seeddesk_test_seal::hang_guard::now()),
            ))
            .unwrap();
    }

    /// An actual daemon-activated service. Its final wait is independent of
    /// bus disconnection so retirement cannot pass because that alone exits it.
    #[test]
    #[ignore = "subprocess entry for the private bus custody regressions"]
    fn held_service_helper() {
        seeddesk_test_seal::seal_test!();
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let socket = address
            .split(',')
            .find_map(|part| part.strip_prefix("unix:path="))
            .unwrap();
        let mut client = BusClient::connect(Path::new(socket));
        assert_eq!(
            client.call_ok(
                Message::call(
                    crate::dbus::BUS_SERVICE,
                    crate::dbus::BUS_PATH,
                    crate::dbus::BUS_INTERFACE,
                    "RequestName"
                )
                .with_body(vec![Value::Str(HELD_SERVICE.into()), Value::Uint32(0)]),
            ),
            vec![Value::Uint32(1)]
        );
        let mut control = UnixStream::connect(std::env::var(HELD_CONTROL).unwrap()).unwrap();
        bounded_stream(&control);
        let birth = Birth::read(std::process::id()).unwrap();
        writeln!(control, "{} {}", birth.pid, birth.start_ticks).unwrap();
        let mut byte = [0];
        control.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"P");
        control.write_all(b"R").unwrap();
        control.read_exact(&mut byte).unwrap();
        panic!("the held service was released instead of retired: {byte:?}");
    }

    fn retirement_after_broker_wait(fail_observation: bool) {
        let directory = tempfile::tempdir().unwrap();
        let services = directory.path().join("services");
        fs::create_dir(&services).unwrap();
        let executable = std::env::current_exe().unwrap();
        let executable = executable.to_str().unwrap();
        assert!(!executable.contains(['"', '\\', '\n']));
        // The address pipe is closed after its one receipt. Keep the nested
        // test runner's progress output away from that daemon-owned stream.
        let entry = directory.path().join("held-service.sh");
        seeddesk_atomic_file::write(
            &entry,
            format!(
                "exec \"{executable}\" --exact {HELD_HELPER} --ignored --nocapture >/dev/null\n",
            ),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            services.join(format!("{HELD_SERVICE}.service")),
            format!(
                "[D-BUS Service]\nName={HELD_SERVICE}\nExec=/bin/sh \"{}\"\n",
                entry.display(),
            ),
        )
        .unwrap();
        let socket = directory.path().join("private-bus");
        let configuration = directory.path().join("bus.conf");
        seeddesk_atomic_file::write(&configuration, format!(
            "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\n<servicedir>{}</servicedir><policy context=\"default\"><allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>\n",
            socket.display(), services.display(),
        )).unwrap();
        let control_path = directory.path().join("held-service");
        let listener = std::os::unix::net::UnixListener::bind(&control_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut command = Command::new(DBUS_DAEMON);
        command
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!("--config-file={}", configuration.display()))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(HELD_CONTROL, &control_path)
            .env(
                seeddesk_test_seal::SEALED_TEST_ENV,
                std::env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
            )
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut starting = StartingBusProcess::spawn(&mut command).unwrap();
        drop(command);
        starting.reserve_group().unwrap();
        let (_, announced) = starting.address().unwrap();
        assert_eq!(announced, socket);
        let mut client = BusClient::connect(&socket);
        assert_eq!(
            client.call_ok(
                Message::call(
                    crate::dbus::BUS_SERVICE,
                    crate::dbus::BUS_PATH,
                    crate::dbus::BUS_INTERFACE,
                    "StartServiceByName"
                )
                .with_body(vec![Value::Str(HELD_SERVICE.into()), Value::Uint32(0)]),
            ),
            vec![Value::Uint32(1)]
        );
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let mut control = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("accept the held service's receipt: {error}"),
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the activated service sent no receipt"
            );
            std::thread::yield_now();
        };
        bounded_stream(&control);
        let mut text = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&control), &mut text).unwrap();
        let fields = text.split_whitespace().collect::<Vec<_>>();
        assert_eq!(fields.len(), 2);
        let birth = Birth {
            pid: fields[0].parse().unwrap(),
            start_ticks: fields[1].parse().unwrap(),
        };
        let service = PinnedBusProcess::open(birth).unwrap().unwrap();
        let reported_pid = client.call_ok(
            Message::call(
                crate::dbus::BUS_SERVICE,
                crate::dbus::BUS_PATH,
                crate::dbus::BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(HELD_SERVICE.into())]),
        );
        assert_eq!(
            reported_pid,
            vec![Value::Uint32(birth.pid)],
            "D-Bus must retain the caller's actual PID namespace"
        );
        let (mut daemon, mut custody) = starting.transfer();
        let anchor = PinnedBusProcess::open(custody.anchor_birth)
            .unwrap()
            .unwrap();
        assert!(custody.group_members().unwrap().contains(&birth));
        daemon.kill().unwrap();
        daemon.wait().unwrap();
        assert!(!custody.daemon.present().unwrap());
        // A positive reply after the broker's wait proves this original
        // activated service is still running, rather than already self-exited.
        control.write_all(b"P").unwrap();
        let mut reply = [0];
        control.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"R");
        assert!(service.present().unwrap());
        custody.fail_observation_once = fail_observation;
        let outcome = custody.retire();
        if fail_observation {
            assert!(outcome
                .unwrap_err()
                .to_string()
                .contains("injected private bus observation failure"));
        } else {
            outcome.unwrap();
        }
        assert!(
            !service.present().unwrap(),
            "the activated service was not reaped before retirement returned"
        );
        assert!(
            !anchor.present().unwrap(),
            "the reservation anchor was not reaped"
        );
        assert!(!custody.daemon.present().unwrap());
        // Dropping custody after the broker has waited must never attempt a
        // numeric-PID wait or group signal after its reservation was released.
        drop(custody);
    }

    #[test]
    fn a_reaped_daemon_keeps_its_live_activated_service_in_custody() {
        seeddesk_test_seal::seal_test!();
        retirement_after_broker_wait(false);
    }

    #[test]
    fn failed_retirement_observation_still_reaps_the_original_bus_tree() {
        seeddesk_test_seal::seal_test!();
        retirement_after_broker_wait(true);
    }

    /// A private bus answers with the generation's own services, activated
    /// on demand, and the broker holds it as its launch's process until it
    /// goes. Only a launch the session recorded has one, and only one.
    #[test]
    fn a_private_bus_activates_the_generations_services() {
        seeddesk_test_seal::seal_test!();
        let mut session = start_with_a_terminal();
        let launch = launch_terminal(&mut session);
        let bus = session.private_bus(&launch);
        assert!(session.private_bus_registered(&bus));
        let registered = session
            .runtime
            .application_children
            .iter()
            .find(|child| child.child.id() == child_pid(bus.process_id()))
            .expect("the bus is its launch's process");
        assert_eq!(registered.application_id, launch.application_id);
        assert_eq!(
            registered.instance,
            DesktopApplicationInstance::Launch {
                serial: launch.serial
            }
        );
        assert_eq!(registered.launch_context, launch.launch_context);
        assert!(
            session.try_private_bus(&launch, false).is_err(),
            "a launch was given two buses"
        );
        let mut unrecorded = launch.clone();
        unrecorded.serial += 1;
        assert!(
            session.try_private_bus(&unrecorded, false).is_err(),
            "a launch the session never recorded was given a bus"
        );
        assert!(
            bus.address().starts_with("unix:path=/run/user/"),
            "the bus does not listen where the generation's configuration says: {}",
            bus.address()
        );
        assert!(bus.runtime_directory().is_dir());
        let mut client = bus.client();
        for name in [
            "org.freedesktop.Notifications",
            "org.gnome.SessionManager",
            "org.freedesktop.portal.Desktop",
        ] {
            let activatable = client.call_ok(Message::call(
                crate::dbus::BUS_SERVICE,
                crate::dbus::BUS_PATH,
                crate::dbus::BUS_INTERFACE,
                "ListActivatableNames",
            ));
            assert!(
                activatable[0]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|named| named.as_str() == Some(name))),
                "{name} is not activatable on the private bus: {activatable:?}"
            );
        }
        let information = client.call_ok(Message::call(
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "GetServerInformation",
        ));
        assert_eq!(information[0].as_str(), Some("SeedDesk"), "{information:?}");
        let owner = client
            .wait_for_owner("org.freedesktop.Notifications", true)
            .expect("an owner");
        let pid = client.call_ok(
            Message::call(
                crate::dbus::BUS_SERVICE,
                crate::dbus::BUS_PATH,
                crate::dbus::BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(owner)]),
        )[0]
        .as_i64()
        .expect("a process ID");
        let executable = fs::read_link(format!("/proc/{pid}/exe")).unwrap();
        assert_eq!(
            executable,
            fs::read_link(format!("/proc/{}/exe", session.generation_process_id())).unwrap(),
            "the notification service is not the generation program"
        );
        drop(client);
        let daemon = bus.process_id();
        let service = seeddesk_wait::Process::pin(u32::try_from(pid).unwrap())
            .unwrap()
            .expect("the activated service runs while its bus does");
        drop(bus);
        assert!(
            !Path::new(&format!("/proc/{daemon}")).exists(),
            "the private bus outlived its handle"
        );
        // Killed with the daemon's process group; the seal's reaper collects
        // the orphan as soon as it has died.
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        assert!(
            service
                .wait(&|| seeddesk_test_seal::hang_guard::remaining(guard))
                .unwrap(),
            "a service the private bus activated outlived it"
        );
        assert!(
            !alive(pid),
            "a service the private bus activated outlived it"
        );
    }

    /// The harness names the launch a private-bus program speaks for only for the test process
    /// itself and only when the broker carries the harness; without it, process-tree resolution
    /// returns None.
    #[test]
    fn a_broker_without_the_harness_names_no_launch_for_a_program_outside_every_launch() {
        seeddesk_test_seal::seal_test!();
        let mut session = start_with_a_terminal();
        let launch = launch_terminal(&mut session);
        let bus = session.private_bus(&launch);
        let bus_process = u32::try_from(bus.process_id()).expect("a process ID");
        let helper = session
            .runtime
            .application_identity_for_process(bus_process)
            .expect("the bus is its launch's process");
        assert_eq!(helper.application_id, "seedterm");
        let test = std::process::id();
        assert!(
            session
                .runtime
                .application_identity_for_process(test)
                .is_none(),
            "the test process belongs to a launch of its own"
        );
        assert_eq!(
            session
                .runtime
                .delegated_identity(Some(test), Some(&helper)),
            Some(helper.clone()),
            "the harness did not name the launch whose bus carried the test's call"
        );
        // Another process of the machine is its own tree's, harness or not.
        assert_eq!(
            session.runtime.delegated_identity(Some(bus_process), None),
            Some(helper.clone())
        );
        assert_eq!(
            session.runtime.delegated_identity(Some(1), Some(&helper)),
            None
        );
        assert_eq!(session.runtime.delegated_identity(Some(test), None), None);
        assert_eq!(
            session.runtime.delegated_identity(None, Some(&helper)),
            None
        );

        let harness = session.runtime.application_session.harness.take();
        let production = session
            .runtime
            .delegated_identity(Some(test), Some(&helper));
        session.runtime.application_session.harness = harness;
        assert_eq!(
            production, None,
            "a broker without the harness named a launch for a process outside every launch"
        );
    }

    /// Cleanup owns its read even when the caller has not sent a request and
    /// every service watchdog is frozen on the session's manual clock.
    #[test]
    fn dropping_the_account_relay_cancels_a_withheld_request_without_moving_time() {
        seeddesk_test_seal::seal_test!();
        let mut session = start_with_a_terminal();
        let launch = launch_terminal(&mut session);
        let _bus = session.private_bus(&launch);
        // SAFETY: getuid has no failure mode.
        let uid = unsafe { libc::getuid() };
        let call = crate::desktop_service::WithheldCall::connect(
            &crate::desktop_service::socket_path(uid),
        )
        .expect("connect without sending a request");
        session.wait_for("the account relay to read the withheld request", |_| {
            crate::desktop_service::observed::waiting_for_requests() == 1
        });
        let before = session.clock().elapsed();
        let relay = session
            .account_relay
            .take()
            .expect("the private bus's relay");
        let (finished, completion) = std::sync::mpsc::channel();
        let cleanup = std::thread::spawn(move || {
            drop(relay);
            let _ = finished.send(());
        });
        session.wait_for("account relay cleanup to cancel its owned read", |_| {
            completion.try_recv().is_ok()
        });
        cleanup.join().expect("relay cleanup thread");
        assert!(call.closed(), "cleanup left the withheld request open");
        assert_eq!(crate::desktop_service::observed::waiting_for_requests(), 0);
        assert_eq!(session.clock().elapsed(), before);
        session.account_relay = Some(
            AccountRelay::start(&session.event_loop, uid)
                .expect("the stopped relay released the account's socket"),
        );
    }

    #[test]
    fn dropping_an_idle_account_relay_ends_its_fork_inherited_stop_socket() {
        seeddesk_test_seal::seal_test!();
        let mut session = start_with_a_terminal();
        let launch = launch_terminal(&mut session);
        let _bus = session.private_bus(&launch);
        let before = session.clock().elapsed();
        let relay = session
            .account_relay
            .take()
            .expect("the private bus's relay");
        // Keep every descriptor copy alive until cleanup has finished. Merely
        // closing the parent's stop endpoint cannot wake the idle relay.
        let holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
        let (finished, completion) = std::sync::mpsc::channel();
        let cleanup = std::thread::spawn(move || {
            drop(relay);
            let _ = finished.send(());
        });
        session.wait_for(
            "the idle account relay to stop while the fork holds it",
            |_| completion.try_recv().is_ok(),
        );
        cleanup.join().expect("relay cleanup thread");
        assert_eq!(session.clock().elapsed(), before);
        drop(holder);
    }

    /// Whether `pid` names a process that has not died: a zombie waiting to
    /// be reaped has.
    fn alive(pid: i64) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
        })
    }
}
