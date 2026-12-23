use super::*;
#[cfg(test)]
use crate::desktop_protocol::repository_application_specs;
use crate::desktop_protocol::ApplicationLaunchFailureKind;
use crate::desktop_protocol::NetworkCapability;
use crate::spawner::{
    ChildCommand, ChildValue, LaunchChild, Program, Slot, Stream as LaunchStream,
};
use seeddesk_core::journal_writers::SeedDeskJournalWriters;
use std::os::fd::{AsFd, BorrowedFd};

#[path = "launch_output.rs"]
mod launch_output;
pub(super) use launch_output::LaunchOutput;
use launch_output::{launch_streams, open_launch_output, pipeless_launch_streams};

#[derive(Debug)]
struct LaunchFailureCause(ApplicationLaunchFailureKind);
impl std::fmt::Display for LaunchFailureCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "application launch cause: {:?}", self.0)
    }
}
impl std::error::Error for LaunchFailureCause {}

fn application_launch_failure_kind(error: &anyhow::Error) -> ApplicationLaunchFailureKind {
    if let Some(cause) = error.downcast_ref::<LaunchFailureCause>() {
        return cause.0;
    }
    if error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            )
        })
    }) {
        return ApplicationLaunchFailureKind::ProgramUnavailable;
    }
    ApplicationLaunchFailureKind::StartFailed
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApplicationPlacement {
    pub(super) rectangle: Rect,
    pub(super) application: Option<String>,
    /// Opaque generation-owned context carried by this launch. The broker
    /// attaches it to canonical windows but never interprets it.
    pub(super) launch_context: u64,
    /// The process-tree root of this exact launch. Application IDs repeat;
    /// this is what prevents a reconnecting old instance from consuming a
    /// newer same-ID launch's rectangle.
    pub(super) launch_pid: Option<u32>,
    /// What the window taking this rectangle is told about how it arrived: a
    /// queued launch places one window, and everything the broker has to
    /// invent a rectangle for arrived unplaced.
    pub(super) arrival: WindowArrival,
    /// Whether this launch came directly from an explicit foreground desktop
    /// operation. Application-service launches instead prove their intent by
    /// redeeming the token prepared from the source request.
    pub(super) desktop_initiated: bool,
    /// Whether the launch specifies a size; launches leaving size to the program still carry a
    /// fallback rectangle, which is ignored while the program can answer for itself.
    pub(super) size: LaunchSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LaunchPlacement {
    pub(super) rectangle: Rect,
    pub(super) size: LaunchSize,
    pub(super) desktop_initiated: bool,
    /// The broker saw the person's own input lead to this launch: the
    /// desktop answered a local input with it, or redeemed an intent kept
    /// from one.
    pub(super) person_input: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApplicationConnectionIdentity {
    pub(super) application_id: String,
    pub(super) launch_pid: u32,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) launch_context: u64,
    /// The launch was started with [`DesktopAction::LaunchApplication`]'s
    /// `clipboard_without_focus`: its programs use the clipboard through
    /// data control even while none of its windows has the keyboard.
    pub(super) clipboard_without_focus: bool,
    /// The launch was started with [`DesktopAction::LaunchApplication`]'s
    /// `desktop_tools`: its programs use window lists, panels and screen copy
    /// without the person being asked first.
    pub(super) desktop_tools: bool,
}

/// Times a launch from desktop request until connection, complementing broker spawn timing so slow
/// program startup can be distinguished from a slow broker.
#[derive(Clone, Debug)]
pub(super) struct LaunchTiming {
    application_id: String,
    measurement_key: String,
    /// The process-tree root of this launch, which is how a connection is
    /// matched to it exactly rather than by an application ID that repeats.
    pub(super) launch_pid: u32,
    requested: Instant,
    /// Whether anything this launch started has reached the display server
    /// yet. Recorded once: the launch is one wait, however many connections
    /// the program opens over it.
    connected: bool,
}

/// Cap on simultaneous pending launch timings; only non-drawing apps accumulate entries, and
/// dropping the oldest keeps the newest user-awaited launch timed without displacing real bursts.
pub(super) const MAX_PENDING_LAUNCH_TIMINGS: usize = 32;

/// Returns the newest entry for display_number; a stopped server keeps its entry until its WM
/// reports closed while a new server may already reuse that display number.
fn current_x_server(
    servers: &mut [XwaylandInstance],
    display_number: u32,
) -> Option<&mut XwaylandInstance> {
    servers
        .iter_mut()
        .rev()
        .find(|instance| instance.display_number == display_number)
}

/// Per-application Xwayland instance and WM state; separate displays avoid sharing X11 global state
/// by default, though this is not an authorization boundary against same-UID processes.
pub(super) struct XwaylandInstance {
    /// The application this server was started for. Every window it ever maps
    /// belongs to that application, which is how an X11 window gets the same
    /// identity in the desktop's state as a Wayland one.
    pub(super) application_id: String,
    /// The process-tree root of the application launch this server belongs
    /// to. It becomes known immediately after the application is spawned,
    /// before the event loop can dispatch this server or its clients.
    pub(super) launch_pid: Option<u32>,
    /// Exact launch scope, recorded before the event loop can adopt an X11
    /// window from this per-application server.
    pub(super) application_instance: Option<DesktopApplicationInstance>,
    pub(super) launch_context: u64,
    pub(super) display_number: u32,
    /// The Wayland connection this server draws its windows through. Held both
    /// to identify every surface belonging to this server and because the
    /// scale its coordinate space was born with lives on that connection.
    pub(super) client: Client,
    /// Integer device pixels per logical desktop pixel (see [`x_device_scale`]); immutable for the
    /// server's lifetime because changing it later would leave existing X11 input shapes in the old
    /// coordinate space.
    pub(super) device_scale: u32,
    pub(super) xwm: Option<X11Wm>,
    /// What its window manager's connection reports its waits to, from the
    /// moment the manager attached: how an X server that holds up the desktop
    /// is found and ended. See [`super::application_x_server_waits`].
    pub(super) answer: Option<Arc<super::application_x_server_waits::XServerWait>>,
    /// The desktop's clipboard changed since this server was last told of it,
    /// or since one of its own clients last took its clipboard.
    pub(super) clipboard_stale: bool,
    /// The server's process, until its window manager attaches and the
    /// watcher of its waits takes it, to end the server should it hold up
    /// the desktop.
    process: Option<OwnedFd>,
    /// Launch placement for this application's first window; held here instead of the xdg toplevel
    /// queue because an X client maps its window asynchronously whenever it chooses.
    pub(super) placement: Option<LaunchPlacement>,
    /// Override-redirect X11 windows (menus, tooltips, drag icons) in mapped order; none becomes a
    /// canonical window because the desktop does not lay them out.
    pub(super) override_redirect: Vec<X11Surface>,
    /// Last-sent front-to-back stacking order of managed X window IDs; cached so updates run only
    /// on real changes instead of triggering a server grab and flush on every round trip or pointer
    /// move.
    pub(super) stacking: Vec<u32>,
    /// The event source the server's readiness arrives on, while the server is
    /// still the broker's to stop. Removing it drops the last handle to the
    /// process, which is how the server is stopped.
    source: Option<RegistrationToken>,
    pending_launch: Option<PendingLaunch>,
    /// The deadline that starts the launch above without a display, for as
    /// long as the launch is still waiting. Dropped the moment the launch is
    /// taken, whichever way it was taken.
    launch_deadline: Option<XDisplayReadinessDeadline>,
    /// What carries a Wayland drag onto this server, once a drag has ever
    /// asked for one. See [`XDragBridge`].
    pub(super) drag_bridge: Option<XDragBridge>,
    drag_bridge_pending: bool,
    /// The mount namespace this server's socket was bound in, the session
    /// view. Identifies this exact server's record across workers.
    namespace: Arc<OwnedFd>,
    /// The launch this server belongs to: where a helper the broker starts for
    /// it joins, and where the `:0` dispatcher sends that launch's clients.
    pub(super) launch: XLaunch,
    /// True once this server supplies an explicit acquire point on a buffer, proving it actually
    /// uses `linux-drm-syncobj-v1` at runtime rather than merely being a release that supports it.
    pub(super) explicit_sync_seen: bool,
    /// Whether this server has already been reported for handing over a buffer
    /// with no acquire point while the broker was offering the protocol. One
    /// record per server: the regression is the server's, not the frame's.
    pub(super) implicit_sync_reported: bool,
}

pub(super) struct XLaunch {
    /// The launch's runtime directory, by which its helpers join its group.
    pub(super) runtime_directory: PathBuf,
    /// The launch's control group (its `cgroup.procs`). An X client the
    /// dispatcher accepts belongs to this server when it is in this group.
    pub(super) control_group: Option<PathBuf>,
    /// The broker's end of the server's `-handofffd` socket.
    pub(super) handoff: Option<OwnedFd>,
}

/// A launch's X server, prepared off the compositor thread.
pub(super) struct PreparedXServer {
    display: u32,
    xwayland: smithay::xwayland::PreparedXWayland,
    handoff: OwnedFd,
    /// The server's process, by which it is ended if it holds up the desktop.
    process: OwnedFd,
    /// The server's PID, used for outbound backpressure diagnostics instead of
    /// the socketpair's `SO_PEERCRED` (which reports the broker itself).
    server_pid: u32,
}

pub(super) struct XDisplayReadinessDeadline {
    /// Event-loop timer for real-clock runs; `None` under the mocked-clock harness, where
    /// [`Runtime::maintain_x_display_readiness`] fires it on loop turns once `deadline` is reached.
    timer: Option<RegistrationToken>,
    deadline: Instant,
}

/// Persistent unprivileged child bridging Wayland drags onto a private X server (Xwayland lacks DnD
/// translation and rejects direct broker connections); sleeps idle between gestures rather than
/// spawning per drag.
pub(super) struct XDragBridge {
    pub(super) child: Option<LaunchChild>,
    #[cfg(test)]
    pub(super) worker: Option<HeadlessXDragBridge>,
    /// The bridge's own connection to this compositor, which is how its
    /// surface is recognised among every other client's.
    pub(super) client: ClientId,
    /// Single Wayland surface representing this X server during a drag; created after the bridge's
    /// data device, so its arrival also signals the bridge is ready to receive drag offers.
    pub(super) surface: Option<WlSurface>,
    /// The scale this bridge was told the server measures its windows in. It
    /// converts desktop positions with it, so a rescaled server needs a bridge
    /// that heard the new number.
    pub(super) device_scale: u32,
}

impl XDragBridge {
    fn running(&mut self) -> bool {
        #[cfg(test)]
        if let Some(worker) = &self.worker {
            return worker.running();
        }

        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
}

impl Drop for XDragBridge {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.kill();
        reap_terminated_child(child, "X drag bridge");
    }
}

/// Whether a launch opens windows, and so needs a Wayland socket of its own,
/// or is a supervised helper that draws nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LaunchDraws {
    Yes,
    No,
}

/// Private mount namespace and endpoints for one launch, prepared and retained by the fixed spawner
/// from before its X server starts until after its last process exits.
#[derive(Clone)]
pub(super) struct LaunchWorkspace {
    /// The runtime directory this launch owns, which is also where every
    /// endpoint below stands.
    runtime_directory: PathBuf,
    /// Mount namespace shared with the X server so broker-started helpers can join it; needs no
    /// explicit teardown because the kernel destroys it and its mounts once the last fd and process
    /// exit.
    namespace: Arc<OwnedFd>,

    /// The Wayland socket bound for this launch inside that namespace, or
    /// nothing for a supervised helper that draws.
    wayland_socket: PathBuf,
    /// The listener accepting on it, withdrawn by
    /// [`Runtime::retire_launch_workspace`] when the launch ends. A supervised
    /// helper that never draws is given no socket and so has none.
    wayland_source: Option<RegistrationToken>,
    /// The exact cgroup this launch joins. It is a per-launch accounting child
    /// when the kernel accepted the generic counter programs, otherwise the
    /// login session itself. Nothing on a machine without a login session.
    control_group: Option<PathBuf>,
    /// The numeric account prepared for this launch, if there is one. The
    /// broker binds it to the process only after exec confirms the pre-exec
    /// cgroup move actually happened.
    network_launch: Option<u64>,
}

impl LaunchWorkspace {
    /// The broker-retained mount namespace supplied at launch, independently
    /// from a descendant's mutable current namespace.
    pub(super) fn mount_namespace(&self) -> std::os::fd::BorrowedFd<'_> {
        self.namespace.as_fd()
    }

    pub(super) fn control_group_directory(&self) -> Option<&Path> {
        self.control_group.as_deref().and_then(Path::parent)
    }

    /// Creates a test workspace in the broker's own mount namespace owning only `runtime_directory`
    /// (no Wayland/X11/cgroup/network account), so headless self-started processes still get
    /// session-service and shutdown tracking.
    #[cfg(test)]
    pub(super) fn headless(runtime_directory: PathBuf) -> Result<Self> {
        let namespace = File::open("/proc/thread-self/ns/mnt")
            .context("hold the broker's mount namespace for a headless launch")?;
        Ok(Self {
            wayland_socket: runtime_directory.join(LAUNCH_WAYLAND_SOCKET_NAME),
            runtime_directory,
            namespace: Arc::new(OwnedFd::from(namespace)),
            wayland_source: None,
            control_group: None,
            network_launch: None,
        })
    }
}

/// One application launch, held from the moment its X server was started until
/// that server is ready for it.
///
/// An X server tells its clients what it is through properties its window
/// manager writes, and a client reads them in the first milliseconds of its
/// connection: which window manager this is, which scale its windows are
/// measured in, what is on its clipboard. Xwayland answers no client at all
/// until a window manager claims `WM_S0`, and everything the broker states
/// about the server it just took over is written after that — so an
/// application process started beside its server is let in at the same instant
/// the broker begins to describe it, and reads whatever is there.
///
/// It loses that race reliably rather than occasionally. Chromium reads
/// `_NET_WM_NAME` off the window `_NET_SUPPORTING_WM_CHECK` names within a few
/// milliseconds of being let in, while the broker is still starting the
/// unprivileged helper that writes it; a browser under this desktop therefore
/// wore the title bar drawn for a window whose client draws none, however
/// correct the name the desktop had chosen.
///
/// So the launch waits here instead. The application is started once, at the
/// end of the work that makes its server describable, and by then there is
/// nothing left for it to read early.
struct PendingLaunch {
    image_declaration: Option<Arc<launch_images::RetainedLaunchImage>>,
    relay_launcher: bool,
    service_relay_image: Arc<File>,
    required_executable: Option<crate::desktop_protocol::ExecutableLeaseRef>,
    service_context: crate::desktop_protocol::ApplicationServiceContext,
    application_id: String,
    instance: DesktopApplicationInstance,
    launch_context: u64,
    clipboard_without_focus: bool,
    desktop_tools: bool,
    application: ActiveApplication,
    parameters: BTreeMap<String, Vec<u8>>,
    /// A source capability captured while a service request and its recent
    /// input evidence still exist. New tokens are issued immediately before
    /// this process starts; forwarded tokens keep their original expiry.
    activation: Option<PreparedActivation>,
    placement: LaunchPlacement,
    runtime_directory: PathBuf,
    workspace: LaunchWorkspace,
    /// Kept unregistered until the process identity is committed on the
    /// compositor turn. A fast client can queue a connection but cannot be
    /// adopted before its launch lineage exists.
    listener: Option<UnixListener>,
    /// When the desktop asked for this application, so that what the launch
    /// measures stays the wait the person actually had — the server's own
    /// startup included.
    requested: Instant,
    measurement_key: String,
    sandbox: Option<application_sandbox::PreparedAppSandbox>,
}

/// A headless launch keeps the production completion and admission boundary,
/// while replacing only the account spawner and kernel namespace preparation.
#[cfg(test)]
pub(super) struct HeadlessLauncherAdmission {
    pending: PendingLaunch,
    image: ApplicationExecutableIdentities,
}

#[cfg(test)]
impl HeadlessLauncherAdmission {
    pub(super) fn bind(&self, socket: UnixStream, child: &Child) -> Result<LaunchAdmission> {
        LaunchAdmission::bind(
            seeddesk_core::socket_end::EndOnDrop::new(socket),
            self.pending.instance,
            child,
        )
    }

    pub(super) fn complete(self, runtime: &mut Runtime, started: StartedApplication) -> Result<()> {
        runtime.finish_application_process(self.pending, None, Ok((started, self.image)))
    }
}

#[cfg(test)]
impl Runtime {
    pub(super) fn prepare_headless_launcher(
        &mut self,
        launch: &headless::launches::StartedLaunch,
        executable: PathBuf,
        application_executable: Option<PathBuf>,
        workspace: LaunchWorkspace,
    ) -> Result<HeadlessLauncherAdmission> {
        ensure!(
            self.application_session.harness.is_some(),
            "launcher fixture requires a headless session"
        );
        if let Some(image) = &launch.image_declaration {
            image.ensure_consistent()?;
        }
        let mut application = self
            .application_registry
            .applications
            .get(&launch.application_id)
            .context("launcher was not declared by this session")?
            .clone();
        let mut declared = self.wayland.desktop.manifest.applications.clone();
        declared.extend(repository_application_specs(
            &self.repository_catalog,
            &self
                .wayland
                .desktop
                .manifest
                .repository_application_environment,
            self.wayland
                .desktop
                .manifest
                .repository_application_launcher
                .as_ref(),
        ));
        ensure!(
            declared.iter().any(|spec| spec == &application.spec)
                && crate::desktop_protocol::is_service_relay_launcher(
                    &self.wayland.desktop.manifest,
                    &application.spec
                ),
            "fixture requires an accepted generation-declared launcher image and role"
        );
        if application.spec.launcher.is_some() {
            application.launcher_executable = Some(executable);
            application.executable =
                application_executable.context("wrapped fixture requires an application image")?;
        } else {
            ensure!(
                application_executable.is_none(),
                "direct launcher has no separate application image"
            );
            application.executable = executable;
        }
        let image = active_application_executable_identity(&application)?;
        let service_relay_image = self.accepted_service_relay_image()?;
        Ok(HeadlessLauncherAdmission {
            image,
            pending: PendingLaunch {
                image_declaration: launch.image_declaration.clone(),
                relay_launcher: true,
                service_relay_image,
                required_executable: None,
                service_context: launch.service_context.clone(),
                application_id: launch.application_id.clone(),
                instance: DesktopApplicationInstance::Launch {
                    serial: launch.serial,
                },
                launch_context: launch.launch_context,
                clipboard_without_focus: launch.clipboard_without_focus,
                desktop_tools: launch.desktop_tools,
                application,
                parameters: launch.parameters.clone(),
                activation: None,
                placement: LaunchPlacement {
                    rectangle: launch.rectangle,
                    size: launch.size,
                    desktop_initiated: launch.desktop_initiated,
                    person_input: false,
                },
                runtime_directory: workspace.runtime_directory.clone(),
                workspace,
                listener: None,
                requested: crate::clock::measurement(),
                measurement_key: launch_measurement_key(
                    &launch.application_id,
                    &launch.activation_target,
                ),
                sandbox: None,
            },
        })
    }
}

/// One registry mutation and its exact-file rechecks form a single startup
/// boundary. Ordinary launches without image declarations do not wait for it.
#[derive(Default)]
pub(super) struct RegistryImageLifecycle {
    active: bool,
    reserved_worker: Option<BrokerLaunchSlot>,
    deferred: VecDeque<DeferredImageLaunch>,
}

struct DeferredImageLaunch {
    directories: Vec<PathBuf>,
    image: Option<Arc<launch_images::RetainedLaunchImage>>,
    resume: Box<dyn FnOnce(&mut Runtime)>,
}

const MAX_DEFERRED_IMAGE_LAUNCHES: usize = 16;

/// A launch the broker accepted, as its sandbox and process are about to be
/// prepared. One whose opened path leads through a link waits as this for the
/// person's answer, then is prepared again.
#[derive(Clone)]
pub(super) struct AcceptedLaunch {
    application_id: String,
    application: ActiveApplication,
    image_declaration: Option<seeddesk_core::launch_image::LaunchImageDeclaration>,
    relay_launcher: bool,
    required_executable: Option<crate::desktop_protocol::ExecutableLeaseRef>,
    service_context: crate::desktop_protocol::ApplicationServiceContext,
    launch_context: u64,
    clipboard_without_focus: bool,
    desktop_tools: bool,
    parameters: BTreeMap<String, Vec<u8>>,
    activation_target: LaunchActivationTarget,
    #[cfg(test)]
    activation_source: LaunchActivationSource,
    activation: Option<PreparedActivation>,
    placement: LaunchPlacement,
    requested: Instant,
    measurement_key: String,
    /// The place the person agreed to open, told the opened path leads there
    /// through a link or touches SeedDesk's own places.
    confirmed_open_path: Option<PathBuf>,
    /// Protected-place answers already kept for this app.
    kept_open_paths: Vec<crate::desktop_protocol::KeptOpenPath>,
}

/// A launch waiting for the person's answer about its opened path.
pub(super) struct WaitingLinkLaunch {
    question: u64,
    /// Where the opened path leads, as the person is shown it.
    target: PathBuf,
    link: bool,
    own_files: Option<crate::desktop_protocol::OwnFilesAsk>,
    launch: AcceptedLaunch,
}

#[derive(Default)]
pub(super) struct OpenPathLinkQuestions {
    next: u64,
    waiting: VecDeque<WaitingLinkLaunch>,
}

static BROKER_LAUNCH_WORKERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
pub(super) struct BrokerLaunchSlot;
impl BrokerLaunchSlot {
    pub(super) fn claim() -> Result<Self> {
        BROKER_LAUNCH_WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < 16).then_some(count + 1)
            })
            .map(|_| Self)
            .map_err(|_| {
                anyhow!("program startup is busy; try again once a launch finishes")
                    .context(LaunchFailureCause(ApplicationLaunchFailureKind::Busy))
            })
    }
}
impl Drop for BrokerLaunchSlot {
    fn drop(&mut self) {
        BROKER_LAUNCH_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Ordinary preparation releases on drop. A retained tree start disables that
/// release before birth is possible: a generic error cannot prove no birth.
struct RemotePreparation {
    workspace: Option<LaunchWorkspace>,
    listener: Option<UnixListener>,
    x_server: Option<PreparedXServer>,
    sandbox: Option<application_sandbox::PreparedAppSandbox>,
    release_on_drop: bool,
}
impl RemotePreparation {
    fn start_helper(
        &mut self,
        retained_tree: bool,
        start: impl FnOnce(&LaunchWorkspace) -> Result<StartedApplication>,
    ) -> Result<StartedApplication> {
        self.release_on_drop = !retained_tree;
        start(self.workspace.as_ref().unwrap())
    }
    fn release_with(&self, release: impl FnOnce(&Path)) {
        if let Some(workspace) = self.workspace.as_ref().filter(|_| self.release_on_drop) {
            release(&workspace.runtime_directory);
        }
    }
}
struct RemoteDispatch(Option<PendingLaunch>);
impl Drop for RemoteDispatch {
    fn drop(&mut self) {
        if let Some(launch) = &self.0 {
            remove_application_runtime_directory(&launch.runtime_directory);
        }
    }
}
pub(super) struct RemoteStarted(Option<StartedApplication>);
struct UnadoptedServer(Option<OwnedFd>);
struct ManagedXChild(Option<LaunchChild>);
impl ManagedXChild {
    fn wait(mut self) -> io::Result<ExitStatus> {
        let result = self.0.as_mut().unwrap().wait();
        if result.is_ok() {
            self.0 = None;
        }
        result
    }
}
impl Drop for ManagedXChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.take() {
            terminate_child_process_group(child, "unadopted X server");
        }
    }
}
impl Drop for UnadoptedServer {
    fn drop(&mut self) {
        if let Some(pidfd) = &self.0 {
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
        }
    }
}
pub(super) struct RemoteHelper {
    preparation: RemotePreparation,
    started: Option<StartedApplication>,
    retained_tree: bool,
}
impl RemoteHelper {
    pub(super) fn take_sandbox(&mut self) -> Option<application_sandbox::PreparedAppSandbox> {
        self.preparation.sandbox.take()
    }

    /// Transfer to a retained supervisor on its worker thread. That worker
    /// owns stop, wait and namespace cleanup even if the compositor stops.
    pub(super) fn into_supervised_parts(
        mut self,
    ) -> (PathBuf, Option<u64>, LaunchWorkspace, StartedApplication) {
        let workspace = self.preparation.workspace.take().unwrap();
        (
            workspace.runtime_directory.clone(),
            workspace.network_launch,
            workspace,
            self.started.take().unwrap(),
        )
    }
}
impl Drop for RemoteHelper {
    fn drop(&mut self) {
        if let Some(mut started) = self.started.take() {
            if self.retained_tree {
                // Retained helpers are created and consumed on their owned
                // worker. Never enter the ordinary PGID/detached-reaper path.
                let retired = started.child.stop_tree().is_ok();
                if !retired {
                    let _ = started.child.kill();
                }
                let ended = started.child.wait().is_ok();
                self.preparation.release_on_drop = retired && ended;
            } else {
                drop(RemoteStarted(Some(started)));
            }
        }
    }
}
impl RemoteStarted {
    pub(super) fn take(&mut self) -> StartedApplication {
        self.0.take().unwrap()
    }
}
impl Drop for RemoteStarted {
    fn drop(&mut self) {
        if let Some(mut started) = self.0.take() {
            kill_child_process_group(started.child.id());
            let _ = started.child.kill();
            // Never turn an abandoned worker result into a compositor wait.
            let _ = thread::Builder::new()
                .name("seeddesk-launch-reaper".to_owned())
                .spawn(move || {
                    let _ = started.child.wait();
                });
        }
    }
}
impl Drop for RemotePreparation {
    fn drop(&mut self) {
        self.x_server = None;
        self.release_with(remove_application_runtime_directory);
    }
}

#[cfg(test)]
mod retained_start_tests {
    use super::*;

    #[test]
    fn retained_start_error_never_releases_the_namespace_on_preparation_drop() {
        for retained in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let runtime = directory.path().join("launch");
            fs::create_dir(&runtime).unwrap();
            let namespace: OwnedFd = File::open("/dev/null").unwrap().into();
            let namespace = Arc::new(namespace);
            let pinned = namespace.clone();
            let mut preparation = RemotePreparation {
                workspace: Some(LaunchWorkspace {
                    runtime_directory: runtime.clone(),
                    namespace,
                    wayland_socket: PathBuf::new(),
                    wayland_source: None,
                    control_group: None,
                    network_launch: None,
                }),
                listener: None,
                x_server: None,
                sandbox: None,
                release_on_drop: true,
            };
            // Inject the failure at the real helper start boundary, after
            // namespace preparation and after a start may have produced a child.
            let result = preparation.start_helper(retained, |workspace| {
                assert!(Arc::ptr_eq(&workspace.namespace, &pinned));
                Err(io::Error::from_raw_os_error(libc::EMFILE).into())
            });
            assert!(result.is_err());
            let released = std::cell::Cell::new(false);
            preparation.release_with(|_| released.set(true));
            assert_eq!(released.get(), !retained);
            // Exercise retained Drop itself without depending on whether this
            // test host has an installed fixed service. Ordinary release was
            // observed through the same production release_with seam above.
            if !retained {
                preparation.workspace.take();
            }
            drop(preparation);
            assert!(runtime.exists());
        }
    }

    fn fixture_context(
        root: &Path,
        destination: LaunchDestination,
        group: Option<LaunchGroupPlan>,
    ) -> RemoteLaunchContext {
        RemoteLaunchContext {
            session: ApplicationSession {
                runtime_export_launcher: Default::default(),
                layout: crate::locations::RuntimeLocations::test_account(1000, root),
                user: "fixture".into(),
                uid: 1000,
                gid: 1000,
                home: root.to_path_buf(),
                run_id: "fixture-run".into(),
                harness: None,
            },
            host: ApplicationHost {
                active_directory: root.to_path_buf(),
                initial_directory: root.to_path_buf(),
                project_root: root.to_path_buf(),
            },
            gpu_environment: Vec::new(),
            destination,
            network_launch: None,
            group,
            session_control_notify: PathBuf::new(),
            idle_inhibitor_socket: PathBuf::new(),
            network_accounting: PathBuf::new(),
            process_io_accounting: PathBuf::new(),
            background_work_available: false,
            x_input_method: false,
            input_method_environment: Vec::new(),
            leases: {
                let leases = root.join("leases");
                fs::create_dir_all(&leases).unwrap();
                ExecutableLeasePool::new(&leases).unwrap()
            },
            running: Arc::new(AtomicBool::new(true)),
            granted_hid_nodes: Default::default(),
        }
    }

    fn fixture_helper_application(root: &Path) -> ActiveApplication {
        let executable = root.join("helper");
        seeddesk_atomic_file::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
        ActiveApplication {
            spec: ApplicationSpec {
                launcher: None,
                id: "fixture-helper".into(),
                source: ApplicationSource::Bundled {
                    artifact: "fixture-helper".into(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
            executable,
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            registry_directory: None,
            build_id: None,
            app_sandbox: None,
        }
    }

    fn retained_start() -> ApplicationStart {
        let (_broker, inherited) = UnixStream::pair().unwrap();
        ApplicationStart {
            admission: None,
            retained_control: Some(Arc::new(inherited.into())),
            program_image: None,
            required_executable: None,
            half: ApplicationHalf::Window,
            standard_input: LaunchStream::Null,
            standard_output: None,
            activation_token: None,
        }
    }

    #[test]
    fn retained_helper_refuses_before_birth_when_plan_is_absent_or_prepare_fails() {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("session-1.scope");
        let delegated = scope.join(crate::spawner::DELEGATED_GROUP);
        fs::create_dir_all(&delegated).unwrap();
        let delegated_procs = delegated.join("cgroup.procs");
        let delegated_kill = delegated.join("cgroup.kill");
        seeddesk_atomic_file::write(&delegated_procs, b"").unwrap();
        seeddesk_atomic_file::write(&delegated_kill, b"").unwrap();
        let app = fixture_helper_application(directory.path());

        // Trigger 2: plan_launch() returns None when network accounting is
        // unavailable and not fixed. Retained helpers must refuse before birth
        // and never turn the shared delegated group into a spawn_tree target.
        let mut unavailable = ApplicationNetworkAccounting::unavailable(directory.path());
        let absent_plan = unavailable.plan_launch(&scope.join("cgroup.procs"), 1);
        assert!(absent_plan.is_none());
        let context = fixture_context(
            directory.path(),
            LaunchDestination::Ordinary(delegated_procs.clone()),
            absent_plan,
        );
        assert!(!context.has_dedicated_group_or_plan());
        let refused = context.helper_checked(app.clone(), BTreeMap::new(), retained_start());
        match refused {
            Err(HelperStartError::BeforeBirth(error)) => {
                assert!(
                    error
                        .to_string()
                        .contains("exclusive per-launch control group"),
                    "unexpected error: {error:#}"
                );
            }
            Ok(_) => panic!("retained helper unexpectedly succeeded without a plan"),
            Err(HelperStartError::MaybeBorn(error)) => {
                panic!("refusal must happen before birth: {error:#}")
            }
        }
        assert_eq!(fs::read(&delegated_kill).unwrap(), b"");

        // Trigger 1: LaunchGroupPlan::prepare() fails and returns None.
        // Retained helpers must still refuse before birth rather than falling
        // back to the shared delegated group with tree-kill custody.
        let mut fixed = ApplicationNetworkAccounting::fixed_unavailable(directory.path());
        let failing_plan = fixed.plan_launch(&scope.join("cgroup.procs"), 2);
        assert!(failing_plan.is_some());
        let context = fixture_context(
            directory.path(),
            LaunchDestination::Ordinary(delegated_procs.clone()),
            failing_plan,
        );
        assert!(context.has_dedicated_group_or_plan());
        let refused = context.helper_checked(app.clone(), BTreeMap::new(), retained_start());
        match refused {
            Err(HelperStartError::BeforeBirth(error)) => {
                assert!(
                    error
                        .to_string()
                        .contains("exclusive per-launch control group"),
                    "unexpected error: {error:#}"
                );
            }
            Ok(_) => panic!("retained helper unexpectedly succeeded after prepare failure"),
            Err(HelperStartError::MaybeBorn(error)) => {
                panic!("refusal must happen before birth: {error:#}")
            }
        }
        assert!(!delegated
            .join(crate::spawner::APPLICATION_CONTROL_GROUP)
            .join("launch-2")
            .exists());
        assert_eq!(fs::read(&delegated_kill).unwrap(), b"");

        // Ordinary launches still keep the shared delegated fallback destination
        // on prepare() failure, without ever acquiring Dedicated proof.
        let ordinary_plan = fixed.plan_launch(&scope.join("cgroup.procs"), 3);
        let mut ordinary = fixture_context(
            directory.path(),
            LaunchDestination::Ordinary(delegated_procs.clone()),
            ordinary_plan,
        );
        ordinary.make_launch_group();
        assert_eq!(ordinary.destination.procs(), delegated_procs.as_path());
        assert!(ordinary.destination.dedicated().is_none());

        // Direct start() defense-in-depth also refuses retained helpers without
        // a proven DedicatedLaunchGroup.
        let direct = fixture_context(
            directory.path(),
            LaunchDestination::Ordinary(delegated_procs.clone()),
            None,
        );
        let workspace = LaunchWorkspace::headless(directory.path().join("runtime")).unwrap();
        let error = direct
            .start(
                "fixture-helper",
                false,
                Command::new("/bin/sh"),
                &workspace,
                &retained_start(),
            )
            .err()
            .expect("direct start must refuse retained helper without dedicated group");
        assert!(
            format!("{error:#}").contains("exclusive per-launch control group"),
            "unexpected error: {error:#}"
        );
        assert_eq!(fs::read(&delegated_kill).unwrap(), b"");

        // A proven dedicated launch group satisfies the admission gate and
        // names only its own isolated launch subtree.
        let dedicated_procs = delegated
            .join(crate::spawner::APPLICATION_CONTROL_GROUP)
            .join("launch-7/cgroup.procs");
        let dedicated =
            crate::spawner::DedicatedLaunchGroup::from_procs(dedicated_procs.clone()).unwrap();
        let ready = fixture_context(
            directory.path(),
            LaunchDestination::Dedicated(dedicated.clone()),
            None,
        );
        assert!(ready.has_dedicated_group_or_plan());
        assert_eq!(ready.require_dedicated_group().unwrap(), &dedicated);
        assert_ne!(
            ready.require_dedicated_group().unwrap().group(),
            delegated.as_path()
        );
    }
}

/// Where a launch's programs join in the cgroup tree: `Dedicated` proves an exclusive per-launch
/// group authorizing `spawner::spawn_tree` and `cgroup.kill`; `Ordinary` keeps the shared delegated
/// fallback so launches still run without granting tree-kill over the shared login group.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LaunchDestination {
    Ordinary(PathBuf),
    Dedicated(crate::spawner::DedicatedLaunchGroup),
}

impl LaunchDestination {
    fn procs(&self) -> &Path {
        match self {
            Self::Ordinary(procs) => procs,
            Self::Dedicated(group) => group.procs(),
        }
    }

    fn dedicated(&self) -> Option<&crate::spawner::DedicatedLaunchGroup> {
        match self {
            Self::Ordinary(_) => None,
            Self::Dedicated(group) => Some(group),
        }
    }
}

/// Distinguishes a helper refusal that failed strictly before process birth
/// (no child exists and any prepared runtime was already released) from an
/// error inside `start_helper` where birth cannot be ruled out.
#[derive(Debug)]
pub(super) enum HelperStartError {
    BeforeBirth(anyhow::Error),
    MaybeBorn(anyhow::Error),
}

impl HelperStartError {
    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::BeforeBirth(error) | Self::MaybeBorn(error) => error,
        }
    }
}

pub(super) struct RemoteLaunchContext {
    session: ApplicationSession,
    host: ApplicationHost,
    gpu_environment: Vec<(String, String)>,
    /// Where the launch's programs join: a proven dedicated group once
    /// [`Self::make_launch_group`] made it, else the shared delegated fallback.
    destination: LaunchDestination,
    network_launch: Option<u64>,
    /// The launch's own group, still to be made off the broker's loop.
    group: Option<LaunchGroupPlan>,
    session_control_notify: PathBuf,
    idle_inhibitor_socket: PathBuf,
    network_accounting: PathBuf,
    process_io_accounting: PathBuf,
    background_work_available: bool,
    /// Whether the person chose an input method, which an X11 program is
    /// pointed at as it starts.
    x_input_method: bool,
    /// What the chosen input method gives every launch, such as the module
    /// Qt reaches it through. Empty while none is chosen.
    input_method_environment: Vec<(String, String)>,
    leases: ExecutableLeasePool,
    running: Arc<AtomicBool>,
    /// The raw HID nodes the root service has granted; a sandbox prepared
    /// for this launch is given only those of its declared devices.
    granted_hid_nodes: hardware_state::hid::GrantedHidNodes,
}
impl RemoteLaunchContext {
    /// Whether this context already holds a proven dedicated launch group or a
    /// pending plan to create one. Retained helpers require this before start.
    pub(super) fn has_dedicated_group_or_plan(&self) -> bool {
        self.destination.dedicated().is_some() || self.group.is_some()
    }

    fn require_dedicated_group(&self) -> Result<&crate::spawner::DedicatedLaunchGroup> {
        self.destination.dedicated().context(
            "retained helper requires an exclusive per-launch control group for tree custody",
        )
    }

    pub(super) fn helper(
        self,
        application: ActiveApplication,
        parameters: BTreeMap<String, Vec<u8>>,
        start: ApplicationStart,
    ) -> Result<RemoteHelper> {
        self.helper_checked(application, parameters, start)
            .map_err(HelperStartError::into_error)
    }

    pub(super) fn helper_checked(
        mut self,
        application: ActiveApplication,
        parameters: BTreeMap<String, Vec<u8>>,
        start: ApplicationStart,
    ) -> std::result::Result<RemoteHelper, HelperStartError> {
        let retained_tree = start.retained_control.is_some();
        if retained_tree {
            // Prove an exclusive per-launch control group before allocating a
            // launch runtime or disabling release_on_drop in start_helper: the
            // shared delegated fallback must never authorize spawn_tree.
            self.make_launch_group();
            self.require_dedicated_group()
                .map_err(HelperStartError::BeforeBirth)?;
        }
        let mut preparation = self
            .prepare(&application, &parameters, LaunchDraws::No, None, &[])
            .map_err(HelperStartError::BeforeBirth)?;
        let workspace = preparation.workspace.as_ref().unwrap();
        let command = self
            .command(
                &application,
                workspace,
                None,
                &parameters,
                &start,
                preparation.sandbox.as_ref(),
            )
            .map_err(HelperStartError::BeforeBirth)?;
        // This must precede the possibly birthing request. On any ambiguous
        // error the core's launch table retains its namespace pin, fixed root
        // retains cleanup custody, and the host manager forbids a successor.
        let started = preparation
            .start_helper(retained_tree, |workspace| {
                self.start(
                    &application.spec.id,
                    application.is_from_external_repository(),
                    command,
                    workspace,
                    &start,
                )
            })
            .map_err(HelperStartError::MaybeBorn)?;
        Ok(RemoteHelper {
            preparation,
            started: Some(started),
            retained_tree,
        })
    }
    /// Makes the launch's own group, once, on the launch worker: making a
    /// group waits on the whole cgroup tree's lock, which the broker's loop
    /// must never do. From here on the launch's programs join it.
    fn make_launch_group(&mut self) {
        if let Some(plan) = self.group.take() {
            if let Some(dedicated) = plan.prepare() {
                self.destination = LaunchDestination::Dedicated(dedicated);
                self.network_launch = Some(plan.serial());
            }
        }
    }
    fn prepare(
        &mut self,
        application: &ActiveApplication,
        parameters: &BTreeMap<String, Vec<u8>>,
        drawing: LaunchDraws,
        confirmed_open_path: Option<&Path>,
        kept_open_paths: &[crate::desktop_protocol::KeptOpenPath],
    ) -> Result<RemotePreparation> {
        self.make_launch_group();
        match &self.destination {
            LaunchDestination::Dedicated(group)
                if drawing == LaunchDraws::Yes && application.spec.id == "mutator" =>
            {
                match crate::resource_control::prepare_frontend_memory(group) {
                    Ok(procs) => self.destination = LaunchDestination::Ordinary(procs),
                    Err(error) => warn!(event = "frontend_memory_protection_unavailable", %error),
                }
            }
            LaunchDestination::Ordinary(procs) => {
                if let Some(shared) = crate::resource_control::shared_launch_destination(procs) {
                    self.destination = LaunchDestination::Ordinary(shared);
                }
            }
            _ => {}
        }
        let endpoints = declared_runtime_endpoints(
            application,
            &self.session,
            &self.host.project_root,
            parameters,
        )?;
        let runtime = crate::spawner::prepare_launch_with_endpoints(&endpoints)?;
        let prepared = (|| -> Result<RemotePreparation> {
            let namespace = crate::spawner::namespace(&runtime)?;
            let listener = if drawing == LaunchDraws::Yes {
                Some(crate::spawner::bind(&runtime, self.destination.procs())?)
            } else {
                None
            };
            let sandbox = application
                .app_sandbox
                .as_ref()
                .filter(|metadata| metadata.is_confined())
                .map(|metadata| {
                    application_sandbox::prepare_app_sandbox(
                        metadata,
                        &self.session.home,
                        self.session.uid,
                        &runtime,
                    )
                    .and_then(|prepared| {
                        prepared
                            .with_program(&application.executable)
                            .with_open_path(
                                parameters,
                                &self.session.home,
                                confirmed_open_path,
                                kept_open_paths,
                                || {
                                    let (places, errors) =
                                        seeddesk_core::protected_places::ProtectedPlaces::for_session(
                                            &self.session.home,
                                            self.session.uid,
                                            Some(&self.host.project_root),
                                        );
                                    for error in errors {
                                        warn!(
                                            event = "protected_places_build_error",
                                            error = %format_args!("{error:#}"),
                                            "could not read one protected-places source during launch preparation"
                                        );
                                    }
                                    places
                                },
                            )?
                            .with_granted_hid_nodes(self.granted_hid_nodes.snapshot())
                            .with_sound(
                                &self.session.login_runtime_directory().join("pulse/native"),
                            )
                    })
                })
                .transpose()?;
            Ok(RemotePreparation {
                workspace: Some(LaunchWorkspace {
                    wayland_socket: if listener.is_some() {
                        runtime.join(LAUNCH_WAYLAND_SOCKET_NAME)
                    } else {
                        PathBuf::new()
                    },
                    runtime_directory: runtime.clone(),
                    namespace: Arc::new(namespace),
                    wayland_source: None,
                    control_group: Some(self.destination.procs().to_path_buf()),
                    network_launch: self.network_launch,
                }),
                listener,
                x_server: None,
                sandbox,
                release_on_drop: true,
            })
        })();
        if prepared.is_err() {
            remove_application_runtime_directory(&runtime);
        }
        prepared
    }
    fn command(
        &self,
        application: &ActiveApplication,
        workspace: &LaunchWorkspace,
        x_display: Option<u32>,
        parameters: &BTreeMap<String, Vec<u8>>,
        start: &ApplicationStart,
        sandbox: Option<&application_sandbox::PreparedAppSandbox>,
    ) -> Result<Command> {
        registered_application_command_with_sandbox(
            application,
            &self.session,
            &LaunchSurroundings {
                background_work_available: self.background_work_available,
                gpu_environment: &self.gpu_environment,
                runtime_directory: &workspace.runtime_directory,
                wayland_display: Path::new(
                    workspace
                        .wayland_socket
                        .file_name()
                        .unwrap_or_else(|| OsStr::new("")),
                ),
                session_control_notify: &self.session_control_notify,
                idle_inhibitor_socket: &self.idle_inhibitor_socket,
                application_network_accounting: &self.network_accounting,
                process_io_accounting: &self.process_io_accounting,
                x_display,
                x_input_method: self.x_input_method,
                input_method_environment: &self.input_method_environment,
                activation_token: start.activation_token.as_deref(),
            },
            &self.host.project_root,
            parameters,
            start.half,
            sandbox,
        )
    }
    /// Single entry point to start one program of `application_id`'s launch; `external_repository`
    /// launches are flagged so their output reaches the journal only labelled.
    fn start(
        &self,
        application_id: &str,
        external_repository: bool,
        command: Command,
        workspace: &LaunchWorkspace,
        start: &ApplicationStart,
    ) -> Result<StartedApplication> {
        ensure!(
            start.retained_control.is_none() || start.admission.is_none(),
            "retained helpers cannot use ordinary launcher admission"
        );
        ensure!(
            self.running.load(Ordering::Acquire),
            "the desktop session ended before program startup"
        );
        if let Some(reference) = &start.required_executable {
            self.leases.require_dispatched(reference)?;
        }
        let socket_guard = ApplicationSocketGuard::remote().context(LaunchFailureCause(
            ApplicationLaunchFailureKind::PreparationFailed,
        ))?;
        let barrier = start
            .admission
            .map(|instance| {
                UnixStream::pair().map(|(broker, child)| {
                    (
                        instance,
                        seeddesk_core::socket_end::EndOnDrop::new(broker),
                        child,
                    )
                })
            })
            .transpose()?;
        let launch = launch_command(&command, start, barrier.as_ref().map(|(_, _, child)| child));
        // The launch's own output pipe. Without one the program still starts,
        // writing to the broker's own streams, which are the session journal,
        // or, for an external repository's launch, to nothing.
        let output = open_launch_output(application_id, start.half, external_repository)
            .inspect_err(|error| {
                if external_repository {
                    warn!(
                        event = "application_output_unkept",
                        error = %format_args!("{error:#}"),
                        "this program's output is discarded"
                    );
                } else {
                    warn!(
                        event = "application_output_unkept",
                        error = %format_args!("{error:#}"),
                        "this program's output goes to the session journal alone"
                    );
                }
            })
            .ok();
        let streams = match &output {
            Some((_, writer)) => launch_streams(start, writer),
            None => pipeless_launch_streams(start, external_repository),
        };
        // The broker keeps no writer of its own: the pipe ends when the
        // launch's last process does.
        let output = output.map(|(output, _)| output);
        // Retained control requires proven exclusive per-launch group custody
        // before the helper can start. Ordinary application launch keeps its
        // existing route without tree-kill authority.
        let child = if start.retained_control.is_some() {
            let dedicated = self.require_dedicated_group().context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?;
            crate::spawner::spawn_tree(&launch, &workspace.runtime_directory, dedicated, streams)
                .context(LaunchFailureCause(
                    ApplicationLaunchFailureKind::PreparationFailed,
                ))?
        } else {
            crate::spawner::spawn(
                &launch,
                &workspace.runtime_directory,
                self.destination.procs(),
                streams,
            )
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?
        };
        drop(launch);
        if let Some(output) = &output {
            output.started(child.id());
        }
        let started = StartedApplication {
            child,
            socket_guard,
            admission: None,
            output,
        };
        if start.retained_control.is_some() {
            // No fallible operation or ordinary unadopted Drop recipe lies
            // between strict tree birth and the retained helper's ownership.
            return Ok(started);
        }
        let mut owned = RemoteStarted(Some(started));
        if let Some((instance, broker, child_endpoint)) = barrier {
            // This descriptor's lifetime is deliberately handed to the child.
            drop(child_endpoint);
            let admission =
                LaunchAdmission::bind(broker, instance, &owned.0.as_ref().unwrap().child)?;
            owned.0.as_mut().unwrap().admission = Some(admission);
        }
        Ok(owned.take())
    }
    fn prepare_x_server(&self, runtime: &Path) -> Result<PreparedXServer> {
        let server = managed_x_server(&self.session)?;
        let (display, listeners) = crate::spawner::bind_x11(runtime, self.destination.procs())?;
        // The `:0` dispatcher hands this server the clients of its launch
        // over this socket; the server adopts one per message.
        let (handoff, server_handoff) = seeddesk_core::launches::seqpacket_pair()?;
        let mut unadopted = UnadoptedServer(None);
        let mut server_pid = None;
        let xwayland = XWayland::prepare_with_launcher(
            display,
            listeners.into_iter().map(OwnedFd::from).collect(),
            x_server_environment(&self.host, &self.session, runtime, &self.gpu_environment),
            Stdio::null(),
            Stdio::inherit(),
            initialize_x11_frame_clocks,
            |command, descriptors| {
                // The server runs in a sandbox of its own, started from the
                // one thread that lasts as long as the broker; see
                // [`application_x_server_sandbox`].
                let mut child = application_x_server_sandbox::start_confined_x_server(
                    application_x_server_sandbox::ConfinedXServerStart {
                        launch: x_server_launch(&server, command, descriptors.listeners.len())?,
                        descriptors: XServerDescriptors::copy(
                            &descriptors,
                            server_handoff.as_fd(),
                        )?,
                        server: server.clone(),
                        runtime: runtime.to_owned(),
                        destination: self.destination.procs().to_owned(),
                    },
                )
                .map_err(|error| io::Error::other(format!("{error:#}")))?;
                let pid = child.id();
                unadopted.0 = Some(match crate::spawner::ManagedChild::pidfd(&child) {
                    Ok(fd) => fd,
                    Err(error) => {
                        let _ = child.kill();
                        reap_terminated_child(child, "unadopted X server");
                        return Err(error);
                    }
                });
                server_pid = Some(pid);
                let child = ManagedXChild(Some(child));
                Ok(smithay::xwayland::XWaylandProcess::new(move || {
                    child.wait()
                }))
            },
        )?;
        let process = unadopted
            .0
            .take()
            .context("the X server's launcher started no process")?;
        let server_pid = server_pid.context("the X server's launcher recorded no PID")?;
        Ok(PreparedXServer {
            display,
            xwayland,
            handoff,
            process,
            server_pid,
        })
    }
}

/// Builds Smithay's managed X server command with each FD slot named (`-wm`, `-displayfd`,
/// `-handofffd`, `-listenfd`, `WAYLAND_SOCKET`); descriptors are inherited later in
/// `XServerDescriptors::hand_over`.
fn x_server_launch(
    server: &Path,
    command: &Command,
    listeners: usize,
) -> io::Result<ChildCommand<'static>> {
    if listeners > X_LISTENER_SLOTS.len() {
        return Err(io::Error::other(
            "an X server was given more listeners than it has slots",
        ));
    }
    let mut launch = ChildCommand::from_command(command);
    launch
        .set_program(Program::path(server))
        .arg("-wm")
        .arg(ChildValue::number(Slot::X_WINDOW_MANAGER))
        .arg("-displayfd")
        .arg(ChildValue::number(Slot::X_DISPLAY_READY))
        .arg("-handofffd")
        .arg(ChildValue::number(Slot::X_CLIENT_HANDOFF))
        .env(
            "WAYLAND_SOCKET",
            ChildValue::number(Slot::WAYLAND_CONNECTION),
        )
        .env("PATH", APPLICATION_PATH);
    for slot in &X_LISTENER_SLOTS[..listeners] {
        launch.arg("-listenfd").arg(ChildValue::number(*slot));
    }
    Ok(launch)
}

const X_LISTENER_SLOTS: [Slot; 2] = [Slot::X_VIEW_LISTENER, Slot::X_MACHINE_LISTENER];

/// Broker's own copies of managed X server FDs held only during spawn and closed immediately after;
/// the readiness pipe's write end in particular must remain solely with the server or the broker
/// never sees it close.
pub(super) struct XServerDescriptors {
    wayland: OwnedFd,
    window_manager: OwnedFd,
    display_ready: OwnedFd,
    handoff: OwnedFd,
    listeners: Vec<OwnedFd>,
}

impl XServerDescriptors {
    fn copy(
        descriptors: &smithay::xwayland::XWaylandDescriptors<'_>,
        handoff: BorrowedFd<'_>,
    ) -> io::Result<Self> {
        Ok(Self {
            wayland: descriptors.wayland.try_clone_to_owned()?,
            window_manager: descriptors.window_manager.try_clone_to_owned()?,
            display_ready: descriptors.display_ready.try_clone_to_owned()?,
            handoff: handoff.try_clone_to_owned()?,
            listeners: descriptors
                .listeners
                .iter()
                .map(|listener| listener.try_clone_to_owned())
                .collect::<io::Result<_>>()?,
        })
    }

    pub(super) fn hand_over<'a>(&'a self, launch: &mut ChildCommand<'a>) {
        launch
            .inherit(self.wayland.as_fd(), Slot::WAYLAND_CONNECTION)
            .inherit(self.window_manager.as_fd(), Slot::X_WINDOW_MANAGER)
            .inherit(self.display_ready.as_fd(), Slot::X_DISPLAY_READY)
            .inherit(self.handoff.as_fd(), Slot::X_CLIENT_HANDOFF);
        for (listener, slot) in self.listeners.iter().zip(X_LISTENER_SLOTS) {
            launch.inherit(listener.as_fd(), slot);
        }
    }
}

/// Placeholder geometry for an unplaced window: desktop generation may replace both position and
/// size on placement, and the size acts only as fallback when the client states none.
pub(super) fn default_application_placement() -> ApplicationPlacement {
    ApplicationPlacement {
        rectangle: Rect {
            x: 0,
            y: 0,
            width: 900,
            height: 600,
        },
        application: None,
        launch_context: 0,
        launch_pid: None,
        arrival: WindowArrival::Opened,
        desktop_initiated: false,
        size: LaunchSize::Program,
    }
}

/// Whether an app exit records a crash incident and Mutator investigation; excludes intentional
/// stops, sandbox network setup failures, broker-stopped background halves, system programs, and
/// external-repository apps (inaccessible repo, outside journal text).
fn records_crash_incident(
    outcome: &ApplicationExitOutcome,
    network_failure: bool,
    stopped_on_purpose: bool,
    external_repository: bool,
) -> bool {
    outcome.needs_investigation() && !network_failure && !stopped_on_purpose && !external_repository
}

/// Resolves a Wayland toplevel to its owning launch instead of using a plain FIFO, so an existing
/// app opening a second connection or recreating its UI while another starts neither loses its
/// identity nor steals the other's launch rectangle.
pub(super) fn take_application_placement(
    pending: &mut VecDeque<ApplicationPlacement>,
    application: Option<&ApplicationConnectionIdentity>,
) -> ApplicationPlacement {
    let Some(application) = application else {
        return default_application_placement();
    };
    if let Some(position) = pending.iter().position(|placement| {
        placement.application.as_deref() == Some(&application.application_id)
            && placement.launch_pid == Some(application.launch_pid)
    }) {
        return pending
            .remove(position)
            .unwrap_or_else(default_application_placement);
    }
    let mut placement = default_application_placement();
    placement.application = Some(application.application_id.clone());
    placement.launch_pid = Some(application.launch_pid);
    placement.launch_context = application.launch_context;
    placement
}

pub(super) fn discard_application_placement(
    pending: &mut VecDeque<ApplicationPlacement>,
    application_id: Option<&str>,
    launch_pid: Option<u32>,
) -> bool {
    let Some(position) = pending.iter().position(|queued| {
        queued.application.as_deref() == application_id && queued.launch_pid == launch_pid
    }) else {
        return false;
    };
    pending.remove(position);
    true
}

/// Keys launch metrics by declared desktop-entry identity independently of generic launchers;
/// hashes only that identity (never client names, args, or document paths) and keeps the full
/// digest so case-sensitive IDs stay distinct.
pub(super) fn launch_measurement_key(
    application_id: &str,
    target: &LaunchActivationTarget,
) -> String {
    match target {
        LaunchActivationTarget::ApplicationId { app_id } => {
            format!(
                "entry.{}",
                crate::digest::hex(Sha256::digest(app_id.as_bytes()))
            )
        }
        LaunchActivationTarget::RegisteredApplication
        | LaunchActivationTarget::SystemSelectedApplication => application_id.to_owned(),
    }
}

/// Begin one wait, returning any oldest measurement displaced by the bound.
/// Displacement is reported explicitly, never as a completed startup.
pub(super) fn begin_launch_timing(
    pending: &mut VecDeque<LaunchTiming>,
    application_id: &str,
    measurement_key: &str,
    launch_pid: u32,
    requested: Instant,
) -> Option<(String, Duration)> {
    let displaced = if pending.len() >= MAX_PENDING_LAUNCH_TIMINGS {
        pending.pop_front()
    } else {
        None
    };
    pending.push_back(LaunchTiming {
        application_id: application_id.to_owned(),
        measurement_key: measurement_key.to_owned(),
        launch_pid,
        requested,
        connected: false,
    });
    displaced.map(|timing| {
        (
            timing.measurement_key,
            crate::clock::measured_since(timing.requested),
        )
    })
}

/// The first authenticated display connection is an intermediate milestone,
/// not proof that the program has a window or that the window was presented.
pub(super) fn launch_connected(
    pending: &mut VecDeque<LaunchTiming>,
    launch_pid: u32,
) -> Option<(String, Duration)> {
    let timing = pending
        .iter_mut()
        .find(|timing| timing.launch_pid == launch_pid && !timing.connected)?;
    timing.connected = true;
    Some((
        timing.measurement_key.clone(),
        crate::clock::measured_since(timing.requested),
    ))
}

/// End exactly this launch's wait on its first window with content. Both
/// Wayland clients and per-launch X servers carry the launch root: an unknown
/// root must never consume another launch's timing just because its app matches.
pub(super) fn launch_drawn(
    pending: &mut VecDeque<LaunchTiming>,
    application_id: &str,
    launch_pid: u32,
) -> Option<(String, Duration)> {
    let position = pending.iter().position(|timing| {
        timing.application_id == application_id && timing.launch_pid == launch_pid
    })?;
    let timing = pending.remove(position)?;
    Some((
        timing.measurement_key,
        crate::clock::measured_since(timing.requested),
    ))
}

/// An exited launch that never supplied content is not a successful startup.
/// It may have failed, run without a window, or activated an existing instance.
pub(super) fn launch_ended(
    pending: &mut VecDeque<LaunchTiming>,
    launch_pid: u32,
) -> Option<(String, Duration)> {
    let position = pending
        .iter()
        .position(|timing| timing.launch_pid == launch_pid)?;
    let timing = pending.remove(position)?;
    Some((
        timing.measurement_key,
        crate::clock::measured_since(timing.requested),
    ))
}

pub(super) fn record_launch_wait(measurement_key: &str, stage: &str, waited: Duration) {
    performance::recorder().record_keyed_duration(
        performance::KeyedGroup::ApplicationLaunch,
        &format!("{measurement_key}.{stage}"),
        waited,
    );
}

pub(super) struct ApplicationChild {
    /// What the launch's programs write, kept for its crash capsule.
    pub(super) output: Option<Arc<LaunchOutput>>,
    pub(super) person_chosen_path: Option<Vec<u8>>,
    /// Expected image captured for this launch, never refreshed by a reload.
    pub(super) image_declaration: Option<Arc<launch_images::RetainedLaunchImage>>,
    /// Accepted launcher role captured with this exact executable at dispatch,
    /// never inferred from the current registry after a reload.
    pub(super) relay_launcher: bool,
    pub(super) service_context: crate::desktop_protocol::ApplicationServiceContext,
    pub(super) application_id: String,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) launch_context: u64,
    pub(super) clipboard_without_focus: bool,
    pub(super) desktop_tools: bool,
    pub(super) registry_directory: Option<PathBuf>,
    pub(super) launcher_registry_directory: Option<PathBuf>,
    pub(super) cooperation_host_launcher: Option<Arc<AcceptedApplicationLauncher>>,
    /// The X server started for this launch, which outlives nothing: the
    /// server exists for this one application and is stopped when it ends.
    pub(super) x_display: Option<u32>,
    /// The runtime directory this launch owns, taken back with the launch.
    pub(super) runtime_directory: PathBuf,
    /// The namespace this launch stands in and the Wayland socket bound in it.
    pub(super) workspace: LaunchWorkspace,
    /// Validated records from standard services on this launch's private bus; live producer PIDs
    /// keep this launch's kernel process group even when D-Bus reparents an activated service, and
    /// no caller-supplied application label is retained.
    pub(super) session_control: Vec<ServiceRecord>,
    /// The inherited filter that prevents every descendant from bypassing its
    /// private filesystem X socket view through the host's abstract namespace.
    pub(super) socket_guard: ApplicationSocketGuard,
    pub(super) child: LaunchChild,
    /// Exact identity probed from this bundled executable when its immutable
    /// registry was prepared. A system application has no SeedDesk build.
    pub(super) build_id: Option<String>,
    pub(super) started: Instant,
    pub(super) process_start_ticks: Option<u64>,
    /// Images retained before startup so registry retirement cannot erase
    /// their identities. Direct sources name the same image in both roles.
    pub(super) launcher_image: Arc<File>,
    pub(super) application_image: Arc<File>,
    /// Accepted generation image captured at dispatch, before preparation can
    /// outlive that worker. Later helper activation keeps this exact authority.
    pub(super) service_relay_image: Arc<File>,
    pub(super) executable_device: u64,
    pub(super) executable_inode: u64,
    /// Which of this application's two ways to be started this process is, so
    /// that the one the broker keeps standing can be told from the windows a
    /// person opened.
    pub(super) half: ApplicationHalf,
    /// Confined app-sandbox identity, declared HID grants, and host-side
    /// egress server lifetime guard when launched under Bubblewrap.
    pub(super) sandbox: Option<application_sandbox::RunningSandbox>,
    /// The application comes from an asset repository the person marked
    /// external ([`ActiveApplication::is_from_external_repository`]): its ending
    /// records no crash incident.
    pub(super) external_repository: bool,
}

impl ApplicationChild {
    pub(super) fn connection_identity(&self) -> ApplicationConnectionIdentity {
        ApplicationConnectionIdentity {
            application_id: self.application_id.clone(),
            launch_pid: self.child.id(),
            instance: self.instance,
            launch_context: self.launch_context,
            clipboard_without_focus: self.clipboard_without_focus,
            desktop_tools: self.desktop_tools,
        }
    }
}

/// Opaque application-service call awaiting generation policy; the connection is the reply
/// capability, its optional FD moves at most once into a generic capture destination, and dropping
/// either closes both.
pub(super) struct PendingDesktopServiceRequest {
    pub(super) ending_watch: Option<service_sockets::LifetimeWatch>,
    pub(super) request: u64,
    /// Finite policy waits and established streams have separate budgets.
    pub(super) lifetime: DesktopServiceLifetime,
    /// A replacement must acknowledge this exact stream before output resumes.
    pub(super) subscription_needs_restore: bool,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    /// The socket peer was the exact active generation. Such calls belong to
    /// that generation's process-local service and are closed before any
    /// replacement is prepared or committed.
    pub(super) active_desktop: bool,
    /// Transport ended while policy was unavailable; retain the cancellation
    /// identity until a recovered generation can observe it.
    pub(super) transport_retired: bool,
    /// Kernel birth of the authenticated helper. A fork retaining a socket
    /// must not preserve the departed helper's privilege indefinitely.
    pub(super) helper_process: DesktopApplicationInstance,
    /// The broker verified the program this call speaks for as confined: a
    /// SeedDesk app sandbox or a Flatpak.
    pub(super) confined_caller: bool,
    /// Only a verified relay's exact delegated caller establishes this fact.
    /// Legacy/direct calls carry none. Retain its kernel process handle while
    /// registration or lease resources remain, independently from launch life.
    pub(super) subject: Option<Arc<service_sockets::ServiceSubject>>,
    pub(super) connection: crate::socket_end::EndOnDrop<OwnedFd>,
    pub(super) descriptor: Option<crate::socket_end::EndOnDrop<OwnedFd>>,
}

/// Registered process and its inherited socket-filter worker; the worker may outlive the exited
/// leader because descendants also inherit the kernel listener and closes itself once the last
/// descendant is gone.
pub(super) struct StartedApplication {
    pub(super) admission: Option<LaunchAdmission>,
    pub(super) child: LaunchChild,
    pub(super) socket_guard: ApplicationSocketGuard,
    pub(super) output: Option<Arc<LaunchOutput>>,
}

/// The child cannot create its service domain before its exact launch record
/// is admitted. Its socket is inherited through the existing fixed spawner's
/// descriptor transport; no process-name lookup or retry clock participates.
pub(super) struct LaunchAdmission {
    connection: seeddesk_core::socket_end::EndOnDrop<UnixStream>,
    instance: DesktopApplicationInstance,
    subject: seeddesk_core::service_principal::DelegatedProcessIdentity,
    process: OwnedFd,
}

impl LaunchAdmission {
    fn bind(
        connection: seeddesk_core::socket_end::EndOnDrop<UnixStream>,
        instance: DesktopApplicationInstance,
        child: &impl crate::spawner::ManagedChild,
    ) -> Result<Self> {
        Self::for_pinned_process(connection, instance, child.id(), child.pidfd()?)
    }

    #[cfg(test)]
    fn for_process(
        connection: UnixStream,
        instance: DesktopApplicationInstance,
        pid: u32,
        process: OwnedFd,
    ) -> Result<Self> {
        Self::for_pinned_process(
            seeddesk_core::socket_end::EndOnDrop::new(connection),
            instance,
            pid,
            process,
        )
    }

    fn for_pinned_process(
        connection: seeddesk_core::socket_end::EndOnDrop<UnixStream>,
        instance: DesktopApplicationInstance,
        pid: u32,
        process: OwnedFd,
    ) -> Result<Self> {
        let subject = seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid,
            start_ticks: process_start_ticks(pid)?,
        };
        subject.validate()?;
        ensure!(
            !seeddesk_wait::ready(
                &process,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now
            )?,
            "launcher ended before broker admission"
        );
        connection.set_nonblocking(true)?;
        Ok(Self {
            connection,
            instance,
            subject,
            process,
        })
    }

    pub(super) fn release(mut self, application: &ApplicationChild) -> Result<()> {
        ensure!(
            application.relay_launcher,
            "launch has no accepted service launcher role"
        );
        self.release_for(
            application.instance,
            seeddesk_core::service_principal::DelegatedProcessIdentity {
                pid: application.child.id(),
                start_ticks: application
                    .process_start_ticks
                    .context("admitted launcher has no birth")?,
            },
            (application.executable_device, application.executable_inode),
        )
    }

    fn release_for(
        &mut self,
        instance: DesktopApplicationInstance,
        subject: seeddesk_core::service_principal::DelegatedProcessIdentity,
        executable: (u64, u64),
    ) -> Result<()> {
        ensure!(
            instance == self.instance && subject == self.subject,
            "launcher admission belongs to a different process or launch"
        );
        let image = fs::metadata(format!("/proc/{}/exe", subject.pid))?;
        ensure!(
            (image.dev(), image.ino()) == executable
                && process_start_ticks(subject.pid)? == subject.start_ticks
                && !seeddesk_wait::ready(
                    &self.process,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Now
                )?,
            "launcher changed before broker admission"
        );
        self.connection
            .write_all(&[seeddesk_core::service_principal::SERVICE_LAUNCH_ADMITTED])?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(super) struct ActiveApplication {
    pub(super) spec: ApplicationSpec,
    pub(super) executable: PathBuf,
    pub(super) launcher_executable: Option<PathBuf>,
    pub(super) registry_directory: Option<PathBuf>,
    pub(super) launcher_registry_directory: Option<PathBuf>,
    pub(super) cooperation_host_launcher: Option<Arc<AcceptedApplicationLauncher>>,
    pub(super) build_id: Option<String>,
    pub(super) app_sandbox: Option<application_sandbox::ApplicationSandboxMetadata>,
}

/// One verified direct primary from the registry that admitted a launch.
/// Later helpers use this declaration and retained path rather than looking
/// up a potentially replaced registry entry. This snapshot is not recursive.
#[derive(Clone, Debug)]
pub(super) struct AcceptedApplicationLauncher {
    pub(super) spec: ApplicationSpec,
    pub(super) executable: PathBuf,
    pub(super) registry_directory: Option<PathBuf>,
    pub(super) build_id: Option<String>,
}

impl AcceptedApplicationLauncher {
    pub(super) fn application(&self) -> ActiveApplication {
        ActiveApplication {
            spec: self.spec.clone(),
            executable: self.executable.clone(),
            registry_directory: self.registry_directory.clone(),
            build_id: self.build_id.clone(),
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            app_sandbox: None,
        }
    }
}

impl ActiveApplication {
    /// Whether the app comes from an external asset repository (every repository app counts if the
    /// repository list cannot be read); disables crash investigation and marks its journal output
    /// as outside text.
    pub(super) fn is_from_external_repository(&self) -> bool {
        self.app_sandbox
            .as_ref()
            .is_some_and(|metadata| metadata.trust == RepositoryTrust::External)
    }

    pub(super) fn registry_directories(&self) -> Vec<PathBuf> {
        let mut directories = self.registry_directory.iter().cloned().collect::<Vec<_>>();
        if let Some(launcher) = &self.launcher_registry_directory {
            if self.registry_directory.as_ref() != Some(launcher) {
                directories.push(launcher.clone());
            }
        }
        directories
    }
}

#[derive(Clone)]
pub(super) struct ApplicationExecutableIdentities {
    pub(super) launcher_image: Arc<File>,
    pub(super) application_image: Arc<File>,
    pub(super) launcher: (u64, u64),
}

pub(super) fn active_application_executable_identity(
    application: &ActiveApplication,
) -> Result<ApplicationExecutableIdentities> {
    let application_image = Arc::new(File::open(&application.executable).with_context(|| {
        format!(
            "pin active executable for application {:?}",
            application.spec.id
        )
    })?);
    let launcher_image = match (&application.spec.launcher, &application.launcher_executable) {
        (Some(_), Some(path)) => Arc::new(File::open(path).context("pin accepted launcher image")?),
        (None, None) => application_image.clone(),
        _ => bail!("application launcher was not prepared with its registry"),
    };
    executable_identity(&application_image)?;
    let launcher = executable_identity(&launcher_image)?;
    Ok(ApplicationExecutableIdentities {
        launcher_image,
        application_image,
        launcher,
    })
}

fn executable_identity(image: &File) -> Result<(u64, u64)> {
    let metadata = image
        .metadata()
        .context("inspect retained executable image")?;
    ensure!(
        metadata.is_file() && metadata.dev() > 0 && metadata.ino() > 0,
        "retained executable has no regular-file identity"
    );
    Ok((metadata.dev(), metadata.ino()))
}

fn pin_service_relay_image(
    worker_status: Option<ExitStatus>,
    worker_identity: impl FnOnce() -> Option<u32>,
) -> Result<Arc<File>> {
    // Child::try_wait caches a reaped exit while Child::id still returns the
    // old numeric PID. Refuse it before resolving or pinning that PID again.
    ensure!(
        worker_status.is_none(),
        "accepted desktop generation ended before launch"
    );
    let pid = worker_identity().context("launch has no owned desktop generation")?;
    let process = seeddesk_wait::Process::pin(pid)?
        .context("accepted desktop generation disappeared before launch")?;
    ensure!(
        !process.ended()?,
        "accepted desktop generation ended before launch"
    );
    let image = Arc::new(
        File::open(format!("/proc/{pid}/exe"))
            .context("pin accepted generation service helper image")?,
    );
    executable_identity(&image)?;
    ensure!(
        !process.ended()?,
        "accepted desktop generation ended while pinning its helper image"
    );
    Ok(image)
}

pub(super) fn application_exit_outcome(status: Option<ExitStatus>) -> ApplicationExitOutcome {
    match status {
        Some(status) if status.success() => ApplicationExitOutcome::Success {},
        Some(status) if status.signal().is_some() => ApplicationExitOutcome::Signal {
            signal: status.signal().expect("the guarded status has a signal"),
        },
        Some(status) => match status.code() {
            // Bubblewrap and launch wrappers surface child signals as 128 plus signal; recover the
            // signal so intentional SIGTERM is not treated as a crash while SIGKILL and fault
            // signals retain their meaning.
            Some(code @ 129..=192) => ApplicationExitOutcome::Signal { signal: code - 128 },
            Some(code) => ApplicationExitOutcome::ExitCode { code },
            None => ApplicationExitOutcome::WaitFailed {},
        },
        None => ApplicationExitOutcome::WaitFailed {},
    }
}

const APPLICATION_CRASH_QUEUE_CAPACITY: usize = 8;
const APPLICATION_CRASH_SETTLE: Duration = Duration::from_secs(3);
const APPLICATION_CRASH_JOURNAL_WINDOW: Duration = Duration::from_secs(120);
const APPLICATION_CRASH_CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);
// With the application's own output (`LAUNCH_OUTPUT_TAIL_BYTES`) and the
// session stream, the sections fit `MAX_APPLICATION_CRASH_EVIDENCE_BYTES`.
const APPLICATION_CRASH_JOURNAL_BYTES: usize = 160 * 1024;
const APPLICATION_CRASH_COREDUMP_BYTES: usize = 48 * 1024;
const APPLICATION_CRASH_SESSION_BYTES: usize = 24 * 1024;

pub(super) struct ApplicationCrashRecorder {
    sender: mpsc::SyncSender<ApplicationCrash>,
}

pub(super) struct ApplicationCrash {
    pub(super) report: ApplicationCrashReport,
    pub(super) output: Option<Arc<LaunchOutput>>,
}

struct ApplicationCrashEvidenceWork {
    crash: ApplicationCrash,
    directory: PathBuf,
}

impl ApplicationCrashRecorder {
    pub(super) fn start(group: u32) -> Result<Self> {
        let root = crate::locations::RuntimeLocations::from_session()?
            .resolve(APPLICATION_CRASH_DIRECTORY);
        prepare_application_crash_directory(&root, group)?;
        crate::runtime_trust::verify_desktop_entry(
            &root,
            crate::runtime_trust::RuntimeEntry::Directory,
        )?;
        prune_application_crash_capsules(&root)?;
        let (evidence_sender, evidence_receiver) =
            mpsc::sync_channel::<ApplicationCrashEvidenceWork>(APPLICATION_CRASH_QUEUE_CAPACITY);
        thread::Builder::new()
            .name("seeddesk-app-crash".to_owned())
            .spawn(move || {
                while let Ok(work) = evidence_receiver.recv() {
                    let settle = seeddesk_wait::Once::after(APPLICATION_CRASH_SETTLE);
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt the journal and systemd-coredump finish recording
                    // a crash on their own time and announce it to nobody
                    let _ = seeddesk_wait::pause(&settle);
                    let report = &work.crash.report;
                    match capture_application_crash_evidence(&work.crash).and_then(|bytes| {
                        write_application_crash_file(
                            &work.directory,
                            APPLICATION_CRASH_EVIDENCE_FILE,
                            &bytes,
                            group,
                            MAX_APPLICATION_CRASH_EVIDENCE_BYTES,
                        )
                    }) {
                        Ok(()) => info!(
                            event = "application_crash_capsule_completed",
                            incident = %report.incident_id,
                            application_id = %report.application_id
                        ),
                        Err(error) => error!(
                            event = "application_crash_capsule_failed",
                            incident = %report.incident_id,
                            application_id = %report.application_id,
                            error = %format_args!("{error:#}")
                        ),
                    }
                }
            })
            .context("start the bounded application-crash evidence worker")?;
        let (sender, receiver) =
            mpsc::sync_channel::<ApplicationCrash>(APPLICATION_CRASH_QUEUE_CAPACITY);
        thread::Builder::new()
            .name("seeddesk-app-crash-publish".to_owned())
            .spawn(move || {
                while let Ok(crash) = receiver.recv() {
                    let incident_id = crash.report.incident_id.clone();
                    let application_id = crash.report.application_id.clone();
                    if let Err(error) =
                        publish_application_crash_summary(&root, crash, group, &evidence_sender)
                    {
                        error!(
                            event = "application_crash_capsule_failed",
                            incident = %incident_id,
                            application_id = %application_id,
                            error = %format_args!("{error:#}")
                        );
                    }
                }
            })
            .context("start the application-crash summary publisher")?;
        Ok(Self { sender })
    }

    /// Hands summary publishing and delayed raw evidence capture (giving journald and
    /// systemd-coredump time to record) to recorder threads; fsync on busy disks once froze the
    /// broker loop for 17 seconds and dropped client windows, so full queues refuse rather than
    /// sync here.
    fn record(&self, crash: ApplicationCrash) -> Result<()> {
        crash.report.validate()?;
        match self.sender.try_send(crash) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => bail!(
                "the application-crash recorder is still writing {APPLICATION_CRASH_QUEUE_CAPACITY} earlier capsules"
            ),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                bail!("the application-crash summary publisher has stopped")
            }
        }
    }
}

fn publish_application_crash_summary(
    root: &Path,
    crash: ApplicationCrash,
    group: u32,
    evidence: &mpsc::SyncSender<ApplicationCrashEvidenceWork>,
) -> Result<()> {
    let report = &crash.report;
    let directory = root.join(&report.incident_id);
    fs::create_dir(&directory)
        .with_context(|| format!("create application crash incident {}", report.incident_id))?;
    secure_application_crash_path(&directory, group, 0o750)?;
    let mut summary = serde_json::to_vec_pretty(report)?;
    summary.push(b'\n');
    write_application_crash_file(
        &directory,
        APPLICATION_CRASH_SUMMARY_FILE,
        &summary,
        group,
        MAX_APPLICATION_CRASH_SUMMARY_BYTES,
    )?;
    sync_directory_file(&directory, "application crash incident")?;
    sync_directory_file(root, "application crash capsule directory")?;
    prune_application_crash_capsules(root)?;
    let incident_id = report.incident_id.clone();
    let application_id = report.application_id.clone();
    match evidence.try_send(ApplicationCrashEvidenceWork {
        crash,
        directory: directory.clone(),
    }) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(work)) => {
            // What the process wrote is in memory and costs no collector, so
            // even a capsule written while the recorder is busy keeps it.
            let mut fallback = format!(
                "Application crash evidence capsule\n\n{}\n\nRaw journal and coredump evidence could not be collected because the bounded recorder was already busy.\n",
                serde_json::to_string_pretty(&work.crash.report)?
            );
            push_application_output_section(&mut fallback, work.crash.output.as_deref());
            write_application_crash_file(
                &directory,
                APPLICATION_CRASH_EVIDENCE_FILE,
                fallback.as_bytes(),
                group,
                MAX_APPLICATION_CRASH_EVIDENCE_BYTES,
            )?;
            warn!(
                event = "application_crash_capsule_queue_full",
                incident = %incident_id,
                application_id = %application_id
            );
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            bail!("the application-crash evidence worker has stopped")
        }
    }
    Ok(())
}

fn prepare_application_crash_directory(path: &Path, group: u32) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "application crash capsule root is not a real directory"
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).context("create application crash capsule root")?;
        }
        Err(error) => return Err(error).context("inspect application crash capsule root"),
    }
    secure_application_crash_path(path, group, 0o750)
}

fn secure_application_crash_path(path: &Path, group: u32, mode: u32) -> Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .context("application crash capsule path contains a NUL byte")?;
    if unsafe { libc::chown(c_path.as_ptr(), libc::geteuid(), group) } != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("assign application crash capsule {}", path.display()));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("restrict application crash capsule {}", path.display()))
}

fn write_application_crash_file(
    directory: &Path,
    leaf: &str,
    bytes: &[u8],
    group: u32,
    maximum: usize,
) -> Result<()> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= maximum,
        "application crash capsule file exceeds its byte limit"
    );
    let temporary = directory.join(format!(".{leaf}.{}.tmp", Uuid::new_v4().simple()));
    let final_path = directory.join(leaf);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("create application crash capsule stage {leaf}"))?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)
            .with_context(|| format!("write application crash capsule {leaf}"))?;
        file.sync_all()
            .with_context(|| format!("sync application crash capsule {leaf}"))?;
        secure_application_crash_path(&temporary, group, 0o640)?;
        // Ownership and mode are part of the frozen capsule, not decoration
        // which may lag its bytes after a sudden power loss.
        file.sync_all()
            .with_context(|| format!("sync application crash capsule {leaf} ownership"))?;
        fs::rename(&temporary, &final_path)
            .with_context(|| format!("publish application crash capsule {leaf}"))?;
        sync_directory_file(directory, "application crash incident")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn sync_directory_file(path: &Path, label: &str) -> Result<()> {
    File::open(path)
        .with_context(|| format!("open {label}"))?
        .sync_all()
        .with_context(|| format!("sync {label}"))
}

pub(super) fn prune_application_crash_capsules(root: &Path) -> Result<()> {
    let mut capsules = Vec::new();
    for entry in fs::read_dir(root).context("list application crash capsules")? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if crate::application_crash::validate_incident_id(name).is_err() {
            continue;
        }
        let metadata = entry.metadata()?;
        if metadata.is_dir() && !entry.file_type()?.is_symlink() {
            capsules.push((metadata.modified().unwrap_or(UNIX_EPOCH), entry.path()));
        }
    }
    capsules.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let remove = capsules
        .len()
        .saturating_sub(MAX_APPLICATION_CRASH_CAPSULES);
    for (_, path) in capsules.into_iter().take(remove) {
        fs::remove_dir_all(&path)
            .with_context(|| format!("prune application crash capsule {}", path.display()))?;
    }
    if remove > 0 {
        sync_directory_file(root, "application crash capsule directory")?;
    }
    Ok(())
}

fn application_crash_time_argument(unix_ms: u64) -> String {
    format!("@{}.{:03}", unix_ms / 1000, unix_ms % 1000)
}

/// A collector's answer for a capsule. Only the newest `maximum` bytes are
/// kept: the lines nearest the crash are the ones that explain it.
fn bounded_application_crash_command(
    command: &mut Command,
    maximum: usize,
    description: &str,
) -> String {
    match bounded_command_output_keeping_newest(
        command,
        APPLICATION_CRASH_CAPTURE_TIMEOUT,
        maximum,
        description,
    ) {
        Ok(output) => {
            let mut text = format!("Command status: {}\n", output.status);
            if output.cut {
                text.push_str(&format!(
                    "[Earlier output was cut to keep the newest {maximum} bytes.]\n"
                ));
            }
            text.push_str(&String::from_utf8_lossy(&output.stdout));
            if !output.stderr.is_empty() {
                text.push_str("\nCommand diagnostic output:\n");
                text.push_str(&String::from_utf8_lossy(&output.stderr));
            }
            text
        }
        Err(error) => format!("Capture unavailable: {error:#}\n"),
    }
}

const APPLICATION_OUTPUT_SECTION: &str = "Application output";

fn push_application_output_section(evidence: &mut String, output: Option<&LaunchOutput>) {
    let body = match output {
        Some(output) => output.tail(),
        None => "SeedDesk kept no output for this process.\n".to_owned(),
    };
    push_bounded_crash_section(evidence, APPLICATION_OUTPUT_SECTION, &body);
}

fn push_bounded_crash_section(output: &mut String, heading: &str, body: &str) {
    let heading = format!("\n## {heading}\n\n");
    if output.len().saturating_add(heading.len()) >= MAX_APPLICATION_CRASH_EVIDENCE_BYTES {
        return;
    }
    output.push_str(&heading);
    let available = MAX_APPLICATION_CRASH_EVIDENCE_BYTES.saturating_sub(output.len());
    let mut end = body.len().min(available);
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    output.push_str(&body[..end]);
}

/// Display managers can retain stderr in a regular session log instead of journald; reopen only
/// that stream (never guess a host log path) using positional reads to preserve the writer's
/// offset, and never drain pipes, sockets, or terminals.
fn application_crash_session_stderr(path: &Path, maximum: usize) -> io::Result<String> {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};

    let not_a_file = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "the inherited session error stream is not a regular file",
        )
    };
    if !fs::metadata(path)?.is_file() {
        return Err(not_a_file());
    }
    // Nonblocking open also covers a descriptor replaced between the metadata
    // check and reopening it. Validate the actual open file before reading.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(not_a_file());
    }
    let end = metadata.len();
    let start = end.saturating_sub(maximum as u64);
    let mut bytes = vec![0; (end - start) as usize];
    let mut read = 0;
    while read < bytes.len() {
        match file.read_at(&mut bytes[read..], start + read as u64) {
            Ok(0) => break,
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    bytes.truncate(read);
    Ok(format!(
        "Retained the last {} bytes available at capture (limit {maximum}). This tail may include earlier messages and other applications.\n{}",
        bytes.len(),
        String::from_utf8_lossy(&bytes)
    ))
}

/// The capsule's journal window: only lines the journal attributes to this
/// account's SeedDesk, since the `seeddesk` identifier is the writer's own word
/// and any account may write it.
fn application_crash_journal_arguments(
    writers: &SeedDeskJournalWriters,
    since: &str,
    until: &str,
) -> Vec<String> {
    let mut arguments: Vec<String> = [
        since,
        until,
        "--lines=4096",
        "--output=short-iso-precise",
        "--show-cursor",
        "--no-pager",
    ]
    .map(str::to_owned)
    .to_vec();
    arguments.extend(writers.match_arguments());
    arguments
}

/// Queries the newest coredump entry for the crashed PID recorded from this account;
/// systemd-coredump captures the crashed process's credentials, so entries with matching fields
/// written by another account carry its UID and are excluded.
fn application_crash_coredump_arguments(
    account_uid: u32,
    pid: u32,
    since: &str,
    until: &str,
) -> Vec<String> {
    let mut arguments: Vec<String> = ["--no-pager", "--no-legend", "--reverse", "-1", since, until]
        .map(str::to_owned)
        .to_vec();
    arguments.extend([
        "info".to_owned(),
        pid.to_string(),
        format!("_UID={account_uid}"),
    ]);
    arguments
}

fn capture_application_crash_evidence(crash: &ApplicationCrash) -> Result<Vec<u8>> {
    let report = &crash.report;
    report.validate()?;
    // Capture before the external collectors run, so their own diagnostics
    // cannot displace the application's final error from this bounded tail.
    let session = application_crash_session_stderr(
        // descriptor-path: in-process the broker reads its own standard error
        Path::new("/proc/self/fd/2"),
        APPLICATION_CRASH_SESSION_BYTES,
    )
    .unwrap_or_else(|error| format!("Session error stream unavailable: {error}\n"));
    let since_ms = report
        .occurred_unix_ms
        .saturating_sub(APPLICATION_CRASH_JOURNAL_WINDOW.as_millis() as u64);
    let until_ms = report
        .occurred_unix_ms
        .saturating_add(APPLICATION_CRASH_SETTLE.as_millis() as u64);
    let since = format!("--since={}", application_crash_time_argument(since_ms));
    let until = format!("--until={}", application_crash_time_argument(until_ms));
    // The broker runs as the account whose applications it starts, so its own
    // UID is the account the capsule's evidence must belong to.
    let account_uid = unsafe { libc::geteuid() };
    let account = crate::authentication::identity::by_uid(account_uid).ok();
    // Unlike the raw journal snapshot, the capsule lists no recorded units:
    // it keeps the account's own lines and root's lines from the units whose
    // names are fixed for this account.
    let writers = SeedDeskJournalWriters::new(
        account_uid,
        account.as_ref().map(|account| account.user.as_str()),
        "",
    );
    let journal = bounded_application_crash_command(
        Command::new("/usr/bin/journalctl").args(application_crash_journal_arguments(
            &writers, &since, &until,
        )),
        APPLICATION_CRASH_JOURNAL_BYTES,
        "freeze an application crash journal window",
    );
    let coredump = bounded_application_crash_command(
        Command::new("/usr/bin/coredumpctl").args(application_crash_coredump_arguments(
            account_uid,
            report.pid,
            &since,
            &until,
        )),
        APPLICATION_CRASH_COREDUMP_BYTES,
        "freeze application coredump metadata",
    );
    application_crash_evidence(
        report,
        crash.output.as_deref(),
        &session,
        &journal,
        &coredump,
    )
}

/// The capsule's evidence file. The process's own output comes first after
/// the summary: it is what says why the process ended, and the sections after
/// it cannot displace it from the bounded file.
fn application_crash_evidence(
    report: &ApplicationCrashReport,
    output: Option<&LaunchOutput>,
    session: &str,
    journal: &str,
    coredump: &str,
) -> Result<Vec<u8>> {
    let mut evidence = format!(
        "SeedDesk application crash evidence\n\n{}\n",
        serde_json::to_string_pretty(report)?
    );
    push_application_output_section(&mut evidence, output);
    push_bounded_crash_section(&mut evidence, "Session error stream", session);
    push_bounded_crash_section(&mut evidence, "SeedDesk journal", journal);
    push_bounded_crash_section(&mut evidence, "Coredump information", coredump);
    if evidence.len() == MAX_APPLICATION_CRASH_EVIDENCE_BYTES {
        const MARKER: &str = "\n[Evidence was cut at the capsule byte limit.]\n";
        let mut keep = evidence.len().saturating_sub(MARKER.len());
        while keep > 0 && !evidence.is_char_boundary(keep) {
            keep -= 1;
        }
        evidence.truncate(keep);
        evidence.push_str(MARKER);
    }
    ensure!(
        !evidence.is_empty() && evidence.len() <= MAX_APPLICATION_CRASH_EVIDENCE_BYTES,
        "application crash evidence exceeds its byte limit"
    );
    Ok(evidence.into_bytes())
}

pub(super) struct LaunchSurroundings<'a> {
    /// Cached host-service readiness; constructing a launch never waits on it.
    pub(super) background_work_available: bool,
    pub(super) gpu_environment: &'a [(String, String)],
    pub(super) runtime_directory: &'a Path,
    pub(super) wayland_display: &'a Path,
    pub(super) session_control_notify: &'a Path,
    /// Stable broker listener to which a private-bus helper keeps one lifetime
    /// connection. The broker authenticates the connecting process; the path
    /// itself grants no authority.
    pub(super) idle_inhibitor_socket: &'a Path,
    /// World-readable, content-free launch network counters. Its document
    /// says explicitly when this kernel cannot supply them.
    pub(super) application_network_accounting: &'a Path,
    /// World-readable, content-free per-process storage counters.
    pub(super) process_io_accounting: &'a Path,
    /// The X server started for this one application, or nothing for an
    /// application that declared it needs none.
    pub(super) x_display: Option<u32>,
    /// Whether that server's programs are pointed at its input method: only
    /// while the person chose one. Xlib composes keys itself for a program
    /// pointed at none, and one pointed at an input method leaves that to it.
    pub(super) x_input_method: bool,
    /// The chosen input method's variables for every launch, applied before
    /// the registry entry's own so an entry still decides for itself.
    pub(super) input_method_environment: &'a [(String, String)],
    /// Fresh standard activation token for an interactive launch. Helpers and
    /// background halves receive none. The X11 startup variable carries the
    /// same opaque proof so both display paths reach one focus policy.
    pub(super) activation_token: Option<&'a str>,
}

pub(super) struct ApplicationStart {
    pub(super) admission: Option<DesktopApplicationInstance>,
    /// Control fd transferred by the fixed spawner to the helper (helper owns inherited copy after
    /// exec); presence opts into guardian-owned descendant custody before birth. Left absent for
    /// ordinary apps/helpers.
    pub(super) retained_control: Option<Arc<OwnedFd>>,
    /// The executable image the broker accepted and holds open, which the
    /// start executes instead of the application's path, so a replaced path
    /// cannot retarget it. Only the cooperation helper is started this way.
    pub(super) program_image: Option<Arc<File>>,
    pub(super) required_executable: Option<crate::desktop_protocol::ExecutableLeaseRef>,
    pub(super) half: ApplicationHalf,
    pub(super) standard_input: LaunchStream,
    /// Stdout override when the broker reads it itself (only clipboard selection converters);
    /// otherwise stdout joins stderr in the launch output pipe.
    pub(super) standard_output: Option<LaunchStream>,
    pub(super) activation_token: Option<String>,
}

impl ApplicationStart {
    pub(super) fn window(
        admission: Option<DesktopApplicationInstance>,
        required_executable: Option<crate::desktop_protocol::ExecutableLeaseRef>,
        activation_token: Option<String>,
    ) -> Self {
        Self {
            admission,
            retained_control: None,
            program_image: None,
            required_executable,
            half: ApplicationHalf::Window,
            standard_input: LaunchStream::Inherit,
            standard_output: None,
            activation_token,
        }
    }

    pub(super) fn background_half(admission: Option<DesktopApplicationInstance>) -> Self {
        Self {
            admission,
            retained_control: None,
            program_image: None,
            required_executable: None,
            half: ApplicationHalf::Background,
            standard_input: LaunchStream::Null,
            standard_output: None,
            activation_token: None,
        }
    }
}

/// What the spawner starts for an application's `command`: the start's held
/// image in place of the path when it holds one, and the descriptors it hands
/// over at their slots, named to the program only by slot.
pub(super) fn launch_command<'a>(
    command: &Command,
    start: &'a ApplicationStart,
    admission: Option<&'a UnixStream>,
) -> ChildCommand<'a> {
    let mut launch = ChildCommand::from_command(command);
    if let Some(image) = &start.program_image {
        launch.set_program(&**image);
    }
    if let Some(admission) = admission {
        launch
            .env(
                seeddesk_core::service_principal::SERVICE_LAUNCH_ADMISSION_ENV,
                ChildValue::number(Slot::SERVICE_LAUNCH_ADMISSION),
            )
            .inherit(admission.as_fd(), Slot::SERVICE_LAUNCH_ADMISSION);
    }
    if let Some(control) = &start.retained_control {
        launch.inherit(control.as_fd(), Slot::COOPERATION_CONTROL);
    }
    launch
}

/// Window vs Background launch half for an entry; both share the executable, working directory,
/// environment, and private namespace, differing only in arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplicationHalf {
    Window,
    Background,
}

/// Validate original bytes before `Command` can replace an argument containing
/// NUL with its internal error placeholder. The spawner serializes public args.
pub(super) fn validate_application_argv(program: &OsStr, arguments: &[OsString]) -> Result<()> {
    use crate::desktop_protocol::{MAX_APPLICATION_ARGUMENTS, MAX_LAUNCH_PARAMETER_BYTES};
    ensure!(
        arguments.len() <= MAX_APPLICATION_ARGUMENTS,
        "application command contains too many arguments"
    );
    for value in std::iter::once(program).chain(arguments.iter().map(OsString::as_os_str)) {
        let bytes = value.as_bytes();
        ensure!(
            bytes.len() <= MAX_LAUNCH_PARAMETER_BYTES && !bytes.contains(&0),
            "application command contains a zero byte or oversized argument"
        );
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn registered_application_command(
    application: &ActiveApplication,
    session: &ApplicationSession,
    placement: &LaunchSurroundings,
    project_root: &Path,
    parameters: &BTreeMap<String, Vec<u8>>,
    half: ApplicationHalf,
) -> Result<Command> {
    registered_application_command_with_sandbox(
        application,
        session,
        placement,
        project_root,
        parameters,
        half,
        None,
    )
}

pub(super) fn registered_application_command_with_sandbox(
    application: &ActiveApplication,
    session: &ApplicationSession,
    placement: &LaunchSurroundings,
    project_root: &Path,
    parameters: &BTreeMap<String, Vec<u8>>,
    half: ApplicationHalf,
    sandbox: Option<&application_sandbox::PreparedAppSandbox>,
) -> Result<Command> {
    let program = match (&application.spec.launcher, &application.launcher_executable) {
        (Some(_), Some(path)) => path,
        (None, None) => &application.executable,
        _ => bail!("application launcher was not prepared with its registry"),
    };
    let mut argv = Vec::new();
    if let Some(launcher) = &application.spec.launcher {
        argv.extend(launcher.arguments.iter().map(OsString::from));
        argv.push(application.executable.as_os_str().to_owned());
    }
    let arguments = match half {
        ApplicationHalf::Window => application.spec.arguments.as_slice(),
        ApplicationHalf::Background => application.spec.background.as_deref().unwrap_or_default(),
    };
    argv.extend(arguments.iter().filter_map(|argument| {
        expanded_application_value(argument, &session.home, project_root, parameters)
    }));
    validate_application_argv(program.as_os_str(), &argv)?;
    let (final_program, final_argv) = if let Some(prepared) = sandbox {
        application_sandbox::wrap_command_for_sandbox(
            application,
            session,
            placement,
            parameters,
            prepared,
            program,
            &argv,
        )?
    } else {
        (program.clone(), argv)
    };
    let mut command = Command::new(final_program);
    command.args(final_argv);
    command.env_clear();
    // X-declaring launches always get DISPLAY=:0 routed by the broker dispatcher (real display
    // number is deliberately not part of the app contract); others get an empty DISPLAY.
    let x_display = placement
        .x_display
        .map_or_else(String::new, |_| format!(":{APPLICATION_X11_DISPLAY}"));
    // Private XDG_RUNTIME_DIR hides machine sound sockets, so login runtime Pulse and PipeWire
    // addresses are passed explicitly; an inactive server address is harmless.
    let login_runtime_directory = session.login_runtime_directory();
    let xauthority = placement
        .runtime_directory
        .join(APPLICATION_XAUTHORITY_NAME);
    // XDG_RUNTIME_DIR is the launch's own runtime directory, private to the
    // account. Display identity names the same launch; a declared cooperation
    // directory is a link below it.
    let wayland_display = if placement.wayland_display.as_os_str().is_empty()
        || placement.wayland_display.is_absolute()
    {
        placement.wayland_display.to_path_buf()
    } else {
        placement.runtime_directory.join(placement.wayland_display)
    };
    let mut sound_server = OsString::from("unix:");
    sound_server.push(login_runtime_directory.join("pulse/native"));
    let commands = launch_commands_directory(
        placement.runtime_directory,
        &session
            .layout
            .resolve(crate::locations::ARTIFACT_DIRECTORY)
            .join("seeddesk"),
    );
    let search_path = application_search_path(&session.home, commands.as_deref());
    application_broker_environment(&mut command, &session.layout);
    for (name, value) in [
        ("HOME", session.home.as_os_str()),
        ("USER", OsStr::new(&session.user)),
        ("LOGNAME", OsStr::new(&session.user)),
        ("XDG_RUNTIME_DIR", placement.runtime_directory.as_os_str()),
        ("PULSE_SERVER", sound_server.as_os_str()),
        ("WAYLAND_DISPLAY", wayland_display.as_os_str()),
        // The session this launch belongs to, by the identity the broker's
        // performance record is filed under: a measurement a program keeps of
        // itself can then be read against that record for one session.
        (crate::diagnostics::RUN_ID_ENV, OsStr::new(&session.run_id)),
        ("DISPLAY", OsStr::new(&x_display)),
        ("XAUTHORITY", xauthority.as_os_str()),
        ("GDK_BACKEND", OsStr::new("wayland")),
        ("XDG_SESSION_TYPE", OsStr::new("wayland")),
        ("XDG_CURRENT_DESKTOP", OsStr::new(SEEDDESK_DESKTOP_IDENTITY)),
        ("XDG_SESSION_DESKTOP", OsStr::new(SEEDDESK_DESKTOP_IDENTITY)),
        ("DESKTOP_SESSION", OsStr::new(SEEDDESK_DESKTOP_IDENTITY)),
        // xdg-utils 1.1.x routes unknown desktops to an Exec-only resolver without DBusActivatable;
        // non-empty GNOME_DESKTOP_SESSION_ID triggers its GIO fallback while keeping XDG identity
        // SeedDesk.
        (
            "GNOME_DESKTOP_SESSION_ID",
            OsStr::new(SEEDDESK_DESKTOP_IDENTITY),
        ),
        ("LANG", OsStr::new("C.UTF-8")),
        ("TERM", OsStr::new("xterm-256color")),
        ("PATH", search_path.as_os_str()),
    ] {
        application_environment(&mut command, name, value);
    }
    for (name, value) in
        launch_broker_endpoints(placement, &login_runtime_directory, sandbox.is_some())
    {
        application_environment(&mut command, name, &value);
    }
    if placement.background_work_available {
        application_environment(
            &mut command,
            BACKGROUND_WORK_SOCKET_ENV,
            OsStr::new(BACKGROUND_WORK_SOCKET_PATH),
        );
    }
    if placement.x_display.is_some() && placement.x_input_method {
        // Each launch's X server has its own input method, which its drag
        // bridge serves under this name.
        application_environment(
            &mut command,
            "XMODIFIERS",
            OsStr::new(&format!(
                "@im={}",
                crate::x_drag_bridge::X_INPUT_METHOD_NAME
            )),
        );
    }
    // Validated with the policy: never a variable the broker owns. The
    // entry's own declarations follow and so still decide for themselves.
    for (name, value) in placement.input_method_environment {
        application_environment(&mut command, name, OsStr::new(value));
    }
    if let Some(token) = placement.activation_token {
        application_environment(&mut command, "XDG_ACTIVATION_TOKEN", OsStr::new(token));
        application_environment(&mut command, "DESKTOP_STARTUP_ID", OsStr::new(token));
    }
    for (name, value) in declared_environment(application, &session.home, project_root, parameters)
    {
        // A declared search path replaces the one above, and SeedDesk's own
        // commands stay on it all the same.
        let value = match (name, commands.as_deref()) {
            ("PATH", Some(commands)) => with_launch_commands(&value, &session.home, commands),
            _ => value,
        };
        application_environment(&mut command, name, &value);
    }

    for (name, value) in placement.gpu_environment {
        application_environment(&mut command, name, OsStr::new(value));
    }
    if let Some(prepared) = sandbox {
        if !prepared.metadata.capabilities.mutator_attention {
            command.env_remove("SEEDDESK_ATTENTION_SUBSCRIPTIONS");
        }
        command.env_remove("SSH_AUTH_SOCK");
        // Only the program asks for its own priority, and it is inside.
        command.env_remove(crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV);
    }
    let working_directory = match application.spec.working_directory {
        ApplicationWorkingDirectory::SessionHome => &session.home,
        ApplicationWorkingDirectory::ProjectRoot => project_root,
    };
    command.current_dir(working_directory);
    Ok(command)
}

/// Broker endpoint env vars on the launch command: given directly to unsandboxed programs, or to
/// the outer session-bus holder when sandboxed (bus-activated services inherit session-control,
/// idle-inhibitor, and PipeWire and refuse to start on layout mismatch). Accounting endpoints serve
/// only the program inside, while Bubblewrap withholds
/// application_sandbox::WITHHELD_BROKER_ENDPOINTS from it.
pub(super) fn launch_broker_endpoints(
    placement: &LaunchSurroundings<'_>,
    login_runtime_directory: &Path,
    sandboxed: bool,
) -> Vec<(&'static str, OsString)> {
    let mut endpoints = vec![
        (
            session_control::NOTIFY_SOCKET_ENV,
            placement.session_control_notify.as_os_str().to_owned(),
        ),
        (
            IDLE_INHIBITOR_BROKER_ENV,
            placement.idle_inhibitor_socket.as_os_str().to_owned(),
        ),
        (
            "PIPEWIRE_RUNTIME_DIR",
            login_runtime_directory.as_os_str().to_owned(),
        ),
    ];
    if !sandboxed {
        endpoints.extend([
            (
                APPLICATION_NETWORK_ACCOUNTING_ENV,
                placement
                    .application_network_accounting
                    .as_os_str()
                    .to_owned(),
            ),
            (
                PROCESS_IO_ACCOUNTING_ENV,
                placement.process_io_accounting.as_os_str().to_owned(),
            ),
        ]);
    }
    endpoints
}

pub(super) fn application_broker_environment(
    command: &mut Command,
    layout: &crate::locations::RuntimeLocations,
) {
    application_environment(
        command,
        seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV,
        layout
            .resolve(crate::locations::ARTIFACT_DIRECTORY)
            .join(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY)
            .as_os_str(),
    );
    application_environment(
        command,
        "SEEDDESK_RUNTIME_LAYOUT",
        OsStr::new(APPLICATION_RUNTIME_LAYOUT),
    );
    application_environment(
        command,
        "SEEDDESK_PERFORMANCE",
        layout
            .resolve(crate::locations::PERFORMANCE_DIRECTORY)
            .as_os_str(),
    );
    application_environment(
        command,
        crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV,
        layout
            .resolve(crate::process_priority::PROCESS_PRIORITY_SOCKET_PATH)
            .as_os_str(),
    );
}

fn application_environment(command: &mut Command, name: &str, value: &OsStr) {
    command.env(name, value);
}

const APPLICATION_RUNTIME_LAYOUT: &str = "account-v1";

/// Entry's declared env vars for one launch: omits unsupplied optional launch values whole and
/// excludes broker-decided GPU selection.
pub(super) fn declared_environment<'a>(
    application: &'a ActiveApplication,
    session_home: &'a Path,
    project_root: &'a Path,
    parameters: &'a BTreeMap<String, Vec<u8>>,
) -> impl Iterator<Item = (&'a str, OsString)> + 'a {
    application
        .spec
        .environment
        .iter()
        .filter(|(name, _)| !hardware_gpu::is_selection_variable(name))
        .filter_map(move |(name, value)| {
            expanded_application_value(value, session_home, project_root, parameters)
                .map(|value| (name.as_str(), value))
        })
}

/// Resolve the immutable generation declaration before asking the fixed
/// spawner for a launch. Only validated relative endpoint names cross that
/// boundary; the privileged component never opens a generation pathname.
pub(super) fn declared_runtime_endpoints(
    application: &ActiveApplication,
    session: &ApplicationSession,
    project_root: &Path,
    parameters: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<String>> {
    use seeddesk_core::application_cooperation::{DISABLED_ENVIRONMENT, REGISTRY_ENVIRONMENT};
    let mut registry = None;
    let mut disabled = false;
    for (name, value) in declared_environment(application, &session.home, project_root, parameters)
    {
        match name {
            DISABLED_ENVIRONMENT => {
                ensure!(
                    value == "1",
                    "invalid application cooperation disable value"
                );
                disabled = true;
            }
            REGISTRY_ENVIRONMENT => registry = Some(PathBuf::from(value)),
            _ => {}
        }
    }
    if disabled {
        return Ok(Vec::new());
    }
    let Some(path) = registry else {
        return Ok(Vec::new());
    };
    let registry = read_cooperation_registry(&path, session.uid)?;
    Ok(registry
        .runtime_endpoints
        .into_iter()
        .map(|endpoint| endpoint.relative_directory)
        .collect())
}

pub(super) fn read_cooperation_registry(
    path: &Path,
    uid: u32,
) -> Result<seeddesk_core::application_cooperation::CooperationRegistry> {
    use seeddesk_core::application_cooperation::{CooperationRegistry, MAX_REGISTRY_BYTES};
    ensure!(
        path.is_absolute(),
        "application cooperation registry must have an absolute path"
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("open the application cooperation declaration")?;
    let facts = file.metadata()?;
    ensure!(facts.is_file() && facts.uid() == uid && facts.mode() & 0o222 == 0 && facts.len() <= MAX_REGISTRY_BYTES, "application cooperation declaration must be a bounded read-only file owned by this session");
    let mut bytes = Vec::new();
    file.take(MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_REGISTRY_BYTES,
        "application cooperation declaration grew while reading"
    );
    let registry: CooperationRegistry =
        serde_json::from_slice(&bytes).context("decode the application cooperation declaration")?;
    registry.validate()?;
    Ok(registry)
}

/// Start generation-supplied code with the broker's desktop account and
/// adopted login. Namespace and cgroup placement are inherited; a root or
/// mismatched account is refused before exec.
pub(super) fn session_command(
    path: &Path,
    session: &ApplicationSession,
    namespace: Option<RawFd>,
    control_group: Option<&Path>,
) -> Command {
    let credentials = session.broker_credentials();
    session_command_with_credentials(path, session, namespace, control_group, credentials)
}

pub(super) fn session_command_with_credentials(
    path: &Path,
    session: &ApplicationSession,
    namespace: Option<RawFd>,
    control_group: Option<&Path>,
    credentials: crate::broker_credentials::BrokerCredentials,
) -> Command {
    let mut command = Command::new(path);
    command.env("SEEDDESK_RUNTIME_LAYOUT", APPLICATION_RUNTIME_LAYOUT);
    if credentials.validate_session(session.uid).is_err() {
        // SAFETY: this child only returns a precomputed refusal before exec.
        unsafe {
            command.pre_exec(|| Err(io::Error::from_raw_os_error(libc::EACCES)));
        }
        return command;
    }
    let _ = (namespace, control_group);
    command
}

#[derive(Debug)]
pub(super) struct BoundedCommandOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    /// Earlier output was dropped to keep the newest within the limit; only
    /// [`BoundedOverflow::KeepNewest`] does that.
    pub(super) cut: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundedOverflow {
    Refuse,
    KeepNewest,
}

fn drain_bounded_pipe<R: Read>(
    pipe: &mut Option<R>,
    output: &mut Vec<u8>,
    max_bytes: usize,
    overflow: BoundedOverflow,
    cut: &mut bool,
    description: &str,
) -> Result<()> {
    let mut buffer = [0_u8; 4096];
    loop {
        let Some(reader) = pipe.as_mut() else {
            return Ok(());
        };
        match reader.read(&mut buffer) {
            Ok(0) => {
                *pipe = None;
                return Ok(());
            }
            Ok(count) => {
                if output.len().saturating_add(count) > max_bytes {
                    if overflow == BoundedOverflow::Refuse {
                        bail!("{description} exceeded its {max_bytes} byte output limit");
                    }
                    *cut = true;
                }
                output.extend_from_slice(&buffer[..count]);
                // Trimmed in steps of at least the limit, so a long capture
                // moves each byte a bounded number of times.
                if output.len() >= max_bytes.saturating_mul(2).max(buffer.len()) {
                    output.drain(..output.len() - max_bytes);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error).with_context(|| format!("read {description}")),
        }
    }
}

const TERMINATED_CHILD_REAP: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.terminated_child_reap");
const CHILD_PROCESS_STOP: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.child_process_stop");

pub(super) fn reap_terminated_child(child: impl Into<LaunchChild>, description: &str) {
    let mut child = child.into();
    if matches!(
        child.wait_before(&TERMINATED_CHILD_REAP.within(TERMINATED_CHILD_REAP_TIMEOUT)),
        Ok(Some(_))
    ) || matches!(child.try_wait(), Ok(Some(_)))
    {
        return;
    }

    let pid = child.id();
    let description = description.to_owned();
    let reaper_description = description.clone();
    if let Err(error) = thread::Builder::new()
        .name("seeddesk-child-reaper".to_owned())
        .spawn(move || {
            if let Err(error) = child.wait() {
                warn!(
                    event = "child_reap_failed",
                    pid,
                    child = %reaper_description,
                    %error
                );
            }
        })
    {
        warn!(
            event = "child_reaper_start_failed",
            pid,
            child = %description,
            %error
        );
    }
}

pub(super) fn kill_child_process_group(process_group: u32) {
    if let Ok(process_group) = i32::try_from(process_group) {
        // A supervised child is started as its own process-group leader, so a
        // negative PID addresses both it and every descendant that inherited
        // that group. ESRCH merely means the whole group has already exited.
        unsafe {
            libc::kill(-process_group, libc::SIGKILL);
        }
    }
}

pub(super) fn terminate_child_process_group(child: impl Into<LaunchChild>, description: &str) {
    let mut child = child.into();
    kill_child_process_group(child.id());
    let _ = child.kill();
    reap_terminated_child(child, description);
}

pub(super) fn stop_child_process_group(
    child: impl Into<LaunchChild>,
    process_group: u32,
    timeout: Duration,
    description: &str,
) {
    let mut child = child.into();
    if let Ok(Some(_)) = child.wait_before(&CHILD_PROCESS_STOP.within(timeout)) {
        // The leader may exit after forking a helper. Its successful exit
        // does not prove that the supervised generation subtree is gone, so
        // clean up the rest of its process group too.
        kill_child_process_group(process_group);
        return;
    }
    kill_child_process_group(process_group);
    let _ = child.kill();
    reap_terminated_child(child, description);
}

#[cfg(test)]
pub(super) fn bounded_command_output(
    command: &mut Command,
    timeout: Duration,
    max_bytes: usize,
    description: &str,
) -> Result<BoundedCommandOutput> {
    bounded_command_output_before(
        command,
        &OperationDeadline::after(timeout, "command"),
        max_bytes,
        description,
    )
}

/// Probes share preparation's remaining batch deadline (never renewed per child) instead of each
/// imposing the standalone limit, avoiding false timeouts under CPU/page contention.
pub(super) fn bounded_application_probe_output(
    command: &mut Command,
    deadline: Option<&OperationDeadline>,
    max_bytes: usize,
    description: &str,
) -> Result<BoundedCommandOutput> {
    let standalone = OperationDeadline::after(BUILD_ID_PROBE_TIMEOUT, "application probe");
    bounded_command_output_before(
        command,
        deadline.unwrap_or(&standalone),
        max_bytes,
        description,
    )
}

fn bounded_command_output_before(
    command: &mut Command,
    deadline: &OperationDeadline,
    max_bytes: usize,
    description: &str,
) -> Result<BoundedCommandOutput> {
    bounded_command_output_with_input(
        command,
        Stdio::null(),
        Some(deadline),
        max_bytes,
        BoundedOverflow::Refuse,
        description,
    )
}

fn bounded_command_output_keeping_newest(
    command: &mut Command,
    timeout: Duration,
    max_bytes: usize,
    description: &str,
) -> Result<BoundedCommandOutput> {
    bounded_command_output_with_input(
        command,
        Stdio::null(),
        Some(&OperationDeadline::after(timeout, "command")),
        max_bytes,
        BoundedOverflow::KeepNewest,
        description,
    )
}

fn bounded_command_output_with_input(
    command: &mut Command,
    input: Stdio,
    deadline: Option<&OperationDeadline>,
    max_bytes: usize,
    overflow: BoundedOverflow,
    description: &str,
) -> Result<BoundedCommandOutput> {
    let check_deadline = || deadline.map_or(Ok(()), |deadline| deadline.check(description));
    check_deadline().with_context(|| format!("{description} timed out"))?;
    command
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = seeddesk_core::descriptor_limit::for_child(command)
        .spawn()
        .with_context(|| format!("start {description}"))?;
    let setup = (|| -> Result<_> {
        let stdout = child.stdout.take().context("bounded child has no stdout")?;
        let stderr = child.stderr.take().context("bounded child has no stderr")?;
        set_nonblocking(stdout.as_raw_fd()).context("make bounded child stdout nonblocking")?;
        set_nonblocking(stderr.as_raw_fd()).context("make bounded child stderr nonblocking")?;
        Ok((stdout, stderr))
    })();
    let (stdout, stderr) = match setup {
        Ok(pipes) => pipes,
        Err(error) => {
            terminate_child_process_group(child, description);
            return Err(error);
        }
    };
    let exited = match seeddesk_wait::Process::of_child(&child) {
        Ok(exited) => exited,
        Err(error) => {
            terminate_child_process_group(child, description);
            return Err(error).with_context(|| format!("watch {description} for its exit"));
        }
    };
    let mut stdout = Some(stdout);
    let mut stderr = Some(stderr);
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut cut = false;
    let mut status = None;
    loop {
        let drain_result = drain_bounded_pipe(
            &mut stdout,
            &mut stdout_bytes,
            max_bytes,
            overflow,
            &mut cut,
            &format!("{description} stdout"),
        )
        .and_then(|()| {
            drain_bounded_pipe(
                &mut stderr,
                &mut stderr_bytes,
                max_bytes,
                overflow,
                &mut cut,
                &format!("{description} stderr"),
            )
        });
        if let Err(error) = drain_result {
            terminate_child_process_group(child, description);
            return Err(error);
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(child_status) => status = child_status,
                Err(error) => {
                    terminate_child_process_group(child, description);
                    return Err(error).with_context(|| format!("wait for {description}"));
                }
            }
        }
        if let Some(status) = status {
            if stdout.is_none() && stderr.is_none() {
                for bytes in [&mut stdout_bytes, &mut stderr_bytes] {
                    let excess = bytes.len().saturating_sub(max_bytes);
                    bytes.drain(..excess);
                }
                return Ok(BoundedCommandOutput {
                    status,
                    stdout: stdout_bytes,
                    stderr: stderr_bytes,
                    cut,
                });
            }
        }
        if let Err(error) = check_deadline() {
            terminate_child_process_group(child, description);
            return Err(error).with_context(|| format!("{description} timed out"));
        }
        let mut watched = Vec::new();
        for pipe in [
            stdout.as_ref().map(AsFd::as_fd),
            stderr.as_ref().map(AsFd::as_fd),
        ]
        .into_iter()
        .flatten()
        {
            watched.push((pipe, seeddesk_wait::Interest::Readable));
        }
        if status.is_none() {
            watched.push((exited.as_fd(), seeddesk_wait::Interest::Readable));
        }
        let waited = match deadline {
            Some(deadline) => seeddesk_wait::first_ready(&watched, &deadline.bound()),
            None => seeddesk_wait::first_ready(&watched, &seeddesk_wait::Forever),
        };
        if let Err(error) = waited {
            terminate_child_process_group(child, description);
            return Err(error).with_context(|| format!("wait for {description}"));
        }
    }
}

const MAX_NEW_FILE_WRITER_REPORT_BYTES: usize = 8 * 1024;

#[cfg(test)]
pub(super) type CopiedFileObserver = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test hook invoked once all bytes are written and before return, letting a test fork there to
    /// prove no broker-held descriptor keeps the file from running.
    pub(super) static COPIED_FILE_WRITTEN: std::cell::RefCell<Option<CopiedFileObserver>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs a COPIED_FILE_WRITTEN hook to fork a ForkedDescriptorHolder held until the returned
/// handle drops; tests must clear the observer once the copy returns.
#[cfg(test)]
pub(super) fn fork_when_a_copy_is_written(
) -> Rc<std::cell::RefCell<Option<seeddesk_test_seal::descriptors::ForkedDescriptorHolder>>> {
    let holder = Rc::new(std::cell::RefCell::new(None));
    let forked = Rc::clone(&holder);
    COPIED_FILE_WRITTEN.set(Some(Box::new(move |_: &Path| {
        forked
            .borrow_mut()
            .get_or_insert_with(seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork);
    })));
    holder
}

/// Clone from a child alone, preserving the caller's read-only descriptor
/// invariant. The caller checks the completed independent inode's length.
pub(super) fn clone_into_new_file_from_child(
    input: &File,
    target: &Path,
    deadline: Option<&OperationDeadline>,
) -> Result<u64> {
    let output = bounded_command_output_with_input(
        &mut crate::executable_copy::clone_command(target)?,
        Stdio::from(input.try_clone()?),
        deadline,
        MAX_NEW_FILE_WRITER_REPORT_BYTES,
        BoundedOverflow::Refuse,
        "clone active application inode",
    )?;
    if !output.status.success() {
        bail!("application inode cloner exited with {}", output.status);
    }
    #[cfg(test)]
    COPIED_FILE_WRITTEN.with_borrow_mut(|written| {
        if let Some(written) = written {
            written(target);
        }
    });
    let metadata = fs::symlink_metadata(target)?;
    if !metadata.is_file() {
        bail!("application inode cloner created no regular file");
    }
    Ok(metadata.len())
}

/// Exclusively creates target (mode 0600) and copies input from a child process so broker forks
/// (apps, probes, X servers) never inherit a write fd blocking execution; broker holds only
/// read-only input. Writes at most max_bytes + 1 bytes so callers detect inputs exceeding
/// max_bytes.
pub(super) fn copy_into_new_file_from_child(
    input: File,
    target: &Path,
    max_bytes: u64,
    deadline: Option<&OperationDeadline>,
    description: &str,
) -> Result<u64> {
    let output = bounded_command_output_with_input(
        &mut crate::executable_copy::command(target, Some(max_bytes)),
        Stdio::from(input),
        deadline,
        MAX_NEW_FILE_WRITER_REPORT_BYTES,
        BoundedOverflow::Refuse,
        description,
    )?;
    if !output.status.success() {
        bail!(
            "{description} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    #[cfg(test)]
    COPIED_FILE_WRITTEN.with_borrow_mut(|written| {
        if let Some(written) = written {
            written(target);
        }
    });
    let metadata = fs::symlink_metadata(target)
        .with_context(|| format!("inspect {} after {description}", target.display()))?;
    if !metadata.is_file() {
        bail!(
            "{} is not the regular file {description} created",
            target.display()
        );
    }
    Ok(metadata.len())
}

/// Write `contents` to `path` as an executable (mode 0755) the broker will
/// run, from a child process as [`copy_into_new_file_from_child`] says, and
/// put it in place with one rename.
#[cfg(test)]
pub(super) fn write_executable_from_child(
    path: &Path,
    contents: &[u8],
    description: &str,
) -> Result<()> {
    use std::io::Seek as _;

    let name = path
        .file_name()
        .with_context(|| format!("{} names no file", path.display()))?;
    let staged = path.with_file_name(format!(".{}.{}", name.to_string_lossy(), Uuid::new_v4()));
    // An anonymous file holds the bytes: it is never executed, so writing it
    // here is harmless, and the writer reads it as it reads any file.
    // SAFETY: the name is a valid C string; the call creates a descriptor.
    let fd = unsafe { libc::memfd_create(c"seeddesk-executable".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("hold the bytes for {description}"));
    }
    // SAFETY: memfd_create returned a new descriptor that nothing else owns.
    let mut input = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    input
        .write_all(contents)
        .and_then(|()| input.rewind())
        .with_context(|| format!("hold the bytes for {description}"))?;
    let expected = u64::try_from(contents.len()).context("executable length overflow")?;
    let installed = (|| -> Result<()> {
        let written = copy_into_new_file_from_child(input, &staged, expected, None, description)?;
        ensure!(
            written == expected,
            "{description} wrote {written} of {expected} bytes"
        );
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .with_context(|| format!("make {} executable", staged.display()))?;
        fs::rename(&staged, path).with_context(|| format!("put {} in place", path.display()))
    })();
    if installed.is_err() {
        let _ = remove_file_if_present(&staged);
    }
    installed
}

/// Reads build identity from the slot stamped by scripts/build_identity.py (required for SeedDesk
/// and asset-repo apps) and refuses files without one. Never runs the binary to query it, avoiding
/// running untrusted code unsandboxed as the broker's child.
pub(super) fn executable_build_id(
    path: &Path,
    label: &str,
    _session: &ApplicationSession,
    deadline: Option<&OperationDeadline>,
) -> Result<String> {
    let operation = format!("read bundled application {label:?} build identity");
    let standalone = OperationDeadline::after(BUILD_ID_PROBE_TIMEOUT, "application probe");
    let deadline = deadline.unwrap_or(&standalone);
    deadline.check(&operation)?;
    let identity = stamped_executable_build_id(path, label)?.with_context(|| {
        format!(
            "application {label:?} executable {} reserves no build identity slot, so SeedDesk \
             cannot tell which build it is and does not run it",
            path.display()
        )
    })?;
    deadline.check(&operation)?;
    Ok(identity)
}

/// The build identity stamped into the executable at `path`, or `None` when
/// the file reserves no slot. Identity is the build's section, not a loader
/// health check: the exact regular inode is held read-only and never started.
pub(super) fn stamped_executable_build_id(path: &Path, label: &str) -> Result<Option<String>> {
    let executable = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("hold application {label:?} executable {}", path.display()))?;
    let metadata = executable.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "application {label:?} executable {} is not an executable regular file",
        path.display()
    );
    let Some(identity) = crate::build_identity::stamped_build_id_of(&executable)
        .with_context(|| format!("read application {label:?} build section"))?
    else {
        return Ok(None);
    };
    let identity = probed_build_identity(label, identity.as_bytes())?;
    ensure!(
        identity != crate::build_identity::UNIDENTIFIED_BUILD_ID,
        "bundled application {label:?} has an unidentified build section"
    );
    info!(event = "application_build_identity_read", method = "stamp");
    Ok(Some(identity))
}

/// Validates a stamped build-slot identity against the exact protocol rules used for
/// controller/manifest requests so the binary's slot cannot widen comparison.
pub(super) fn probed_build_identity(label: &str, stdout: &[u8]) -> Result<String> {
    let answer = std::str::from_utf8(stdout)
        .with_context(|| format!("bundled application {label:?} build identity is not UTF-8"))?;
    let build_id = answer.trim();
    validate_build_identity(build_id).with_context(|| {
        format!("bundled application {label:?} reported an unusable build identity")
    })?;
    Ok(build_id.to_owned())
}

pub(super) fn verify_application_executable(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("stat application {label:?} executable {}", path.display()))?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        bail!(
            "application {label:?} executable {} is not an executable regular file",
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
use crate::system_executables::resolved_system_executable;
pub(super) use crate::system_executables::verify_stable_system_application_executable as verify_stable_system_executable;

/// Ask the installed spawner to verify the managed X server. Sealed tests
/// prepare their own launcher and search path. A missing or unusable managed
/// server refuses only applications that ask for an X display.
pub(super) fn install_xwayland_launcher(
    session: &ApplicationSession,
    host: &ApplicationHost,
) -> Option<String> {
    // Must remain the only directory in the X server's PATH (holding the launcher or nothing),
    // preventing Smithay from finding a distribution X server.
    let directory = x_server_search_path(host);
    #[cfg(test)]
    if session.harness.is_some() {
        return match write_xwayland_launcher(session, &directory) {
            Ok(server) => {
                report_xwayland_installed(session.uid, &directory, &server);
                None
            }
            Err(error) => Some(report_xwayland_unavailable(error)),
        };
    }

    let result = (|| -> Result<PathBuf> {
        let server = managed_x_server(session)?;
        let result = (|| -> Result<()> {
            let mut command = Command::new(&server);
            command
                .env_clear()
                .env("PATH", APPLICATION_PATH)
                .arg("-version");
            // The probe prints one line and exits: a plain child of the
            // broker, in the broker's own group, joins no launch.
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = crate::spawner::LaunchChild::from(
                seeddesk_core::descriptor_limit::for_child(&mut command).spawn()?,
            );
            let bound = crate::clock::Watchdog::named("broker.x_server_probe")
                .within(MANAGED_X_SERVER_PROBE_TIMEOUT);
            let status = match child.wait_before(&bound)? {
                Some(status) => status,
                None => {
                    let _ = child.kill();
                    reap_terminated_child(child, "X server version probe");
                    bail!("the managed X server version probe timed out");
                }
            };
            let mut reported = Vec::new();
            if let Some(out) = child.stdout.take() {
                out.take(MAX_X_SERVER_PROBE_BYTES as u64)
                    .read_to_end(&mut reported)?;
            }
            if let Some(out) = child.stderr.take() {
                out.take(MAX_X_SERVER_PROBE_BYTES as u64)
                    .read_to_end(&mut reported)?;
            }
            validate_x_server_report(status, &String::from_utf8_lossy(&reported))
        })();
        result?;
        Ok(server)
    })();
    match result {
        Ok(server) => {
            report_xwayland_installed(session.uid, &directory, &server);
            None
        }
        Err(error) => Some(report_xwayland_unavailable(error)),
    }
}

fn report_xwayland_installed(uid: u32, directory: &Path, server: &Path) {
    info!(
        event = "xwayland_launcher_installed",
        path = %directory.display(),
        server = %server.display(),
        version = MANAGED_X_SERVER_VERSION,
        build = MANAGED_X_SERVER_BUILD,
        uid
    );
}

fn report_xwayland_unavailable(error: anyhow::Error) -> String {
    let diagnosis = format!("{error:#}");
    warn!(
        event = "xwayland_unavailable",
        error = %diagnosis,
        "applications declaring an X display cannot launch; every Wayland application and the desktop itself are unaffected"
    );
    diagnosis
}

/// Returns the sole PATH directory for X server starts, overriding Smithay's default inheritance of
/// the broker's PATH so Xwayland resolution finds only the launcher or nothing.
pub(super) fn x_server_search_path(host: &ApplicationHost) -> PathBuf {
    host.active_directory.join(XWAYLAND_LAUNCHER_DIRECTORY)
}

/// Appends x_server_search_path last in the X server environment so nothing earlier overrides PATH;
/// the fixture launcher sets the server's search path after executable selection.
pub(super) fn x_server_environment(
    host: &ApplicationHost,
    session: &ApplicationSession,
    runtime_directory: &Path,
    gpu_environment: &[(String, String)],
) -> Vec<(OsString, OsString)> {
    [
        (OsString::from("HOME"), OsString::from(&session.home)),
        (
            OsString::from("XDG_RUNTIME_DIR"),
            OsString::from(runtime_directory),
        ),
    ]
    .into_iter()
    .chain(
        gpu_environment
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    )
    .chain([(
        OsString::from("PATH"),
        OsString::from(x_server_search_path(host)),
    )])
    .collect()
}

#[cfg(test)]
fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}
#[cfg(test)]
fn write_xwayland_launcher(session: &ApplicationSession, directory: &Path) -> Result<PathBuf> {
    let server = managed_x_server(session)?;
    let interpreter = resolved_system_executable(SHELL_PATH, "X server launcher interpreter")?;
    // Beside the applications the broker already copies here and runs: this is
    // the directory the machine gives SeedDesk for exactly that, and a runtime
    // directory is routinely mounted without execution.
    fs::create_dir_all(directory).with_context(|| format!("create {}", directory.display()))?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("restrict {}", directory.display()))?;
    require_executable_filesystem(directory)?;
    let launcher = directory.join(XWAYLAND_LAUNCHER_NAME);
    let script = x_server_launcher(session, &interpreter, &server)?;
    // Run right below, and by every X server after: written by a child, so no
    // fork of the broker's can hold it open for writing when it runs.
    write_executable_from_child(&launcher, script.as_bytes(), "write the X server launcher")
        .with_context(|| format!("write {}", launcher.display()))?;
    require_managed_x_server_release(&launcher)?;
    Ok(server)
}

/// Resolves the single managed X server from the protected runtime with no fallback to PATH,
/// because distribution Xwayland lacks the required linux-drm-syncobj-v1 support.
pub(super) fn managed_x_server(session: &ApplicationSession) -> Result<PathBuf> {
    // Test builds carrying a harness use the checkout's account-owned build-xserver binary instead
    // of a privileged controller installation.
    #[cfg(test)]
    if let Some(harness) = &session.harness {
        return harness.x_server();
    }
    #[cfg(not(test))]
    let _ = session;
    let declared = std::env::var_os(MANAGED_X_SERVER_ENVIRONMENT).with_context(|| {
        format!("{MANAGED_X_SERVER_ENVIRONMENT} is missing from the managed service, so this session was never told which X server it owns")
    })?;
    installed_x_server_for(PathBuf::from(&declared), &session.layout)
}

/// The X server the managed service named, verified as [`managed_x_server`]
/// says: an absolute path, real components, the selected runtime's owner and
/// no group or other writer along its whole path.
fn installed_x_server_for(
    path: PathBuf,
    layout: &crate::locations::RuntimeLocations,
) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!(
            "{MANAGED_X_SERVER_ENVIRONMENT} names {}, which is not an absolute path",
            path.display()
        );
    }
    // Deliberately not canonicalized to something else: what the controller
    // installed is a real file at a real path, and a managed X server reached
    // through a symbolic link is one whose target somebody else chose.
    let metadata = fs::symlink_metadata(&path).with_context(|| {
        format!(
            "inspect the managed X server the controller installed at {}",
            path.display()
        )
    })?;
    if metadata.file_type().is_symlink() {
        bail!(
            "the managed X server {} is a symbolic link rather than the installed executable",
            path.display()
        );
    }
    ensure!(
        layout.uid() != 0,
        "managed X server requires the account runtime"
    );
    crate::runtime_trust::verify_entry(
        layout,
        &path,
        crate::runtime_trust::RuntimeEntry::Executable,
    )?;
    Ok(path)
}

#[cfg(test)]
mod runtime_layout_tests {
    use super::*;
    #[test]
    fn managed_x_server_requires_the_account_layout_and_its_private_executable() {
        let home = tempfile::tempdir().unwrap();
        let layout = crate::locations::RuntimeLocations::test_account(
            unsafe { libc::geteuid() },
            home.path(),
        );
        crate::runtime_installation::prepare_storage(&layout).unwrap();
        let path = layout.resolve(crate::locations::X_SERVER_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        seeddesk_atomic_file::write(&path, b"fixture server").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(installed_x_server_for(path.clone(), &layout).unwrap(), path);
        let root_layout = crate::locations::RuntimeLocations::test_account(0, home.path());
        assert!(installed_x_server_for(path.clone(), &root_layout).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(installed_x_server_for(path.clone(), &layout).is_err());
        let system = PathBuf::from("/usr/bin/true");
        assert!(installed_x_server_for(system.clone(), &root_layout).is_err());
        assert!(installed_x_server_for(system, &layout).is_err());
    }
}

#[cfg(test)]
pub(super) fn require_managed_x_server_release(launcher: &Path) -> Result<()> {
    let output = bounded_command_output(
        Command::new(launcher).arg("-version"),
        MANAGED_X_SERVER_PROBE_TIMEOUT,
        MAX_X_SERVER_PROBE_BYTES,
        "the managed X server version probe",
    )?;
    let reported = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    validate_x_server_report(output.status, &reported)
}
fn validate_x_server_report(status: ExitStatus, reported: &str) -> Result<()> {
    if !status.success() {
        bail!(
            "the managed X server exited with {} instead of reporting its version: {}",
            status,
            summarize_x_server_report(reported)
        );
    }
    if !reported.contains(&format!("Xwayland Version {MANAGED_X_SERVER_VERSION}")) {
        bail!(
            "the installed X server is not the pinned release {MANAGED_X_SERVER_VERSION}: {}",
            summarize_x_server_report(reported)
        );
    }
    if !reported
        .lines()
        .any(|line| line.trim() == MANAGED_X_SERVER_BUILD)
    {
        bail!(
            "the installed X server does not include SeedDesk's X11 cursor support: {}",
            summarize_x_server_report(reported)
        );
    }
    Ok(())
}

/// The first line of what the server said, bounded, for a message a person
/// reads. The server prints its own version banner and nothing of anyone's
/// content, so this carries no user data.
pub(super) fn summarize_x_server_report(reported: &str) -> String {
    let line = reported.lines().find(|line| !line.trim().is_empty());
    let line = line.unwrap_or("(the X server said nothing)").trim();
    line.chars().take(200).collect()
}

/// How much the version probe reads back from the server before giving up. Its
/// answer is two lines.
const MAX_X_SERVER_PROBE_BYTES: usize = 8 * 1024;

/// Fails fast if directory is on a noexec filesystem, avoiding an obscure failure where an X server
/// starts with the wrong credentials.
#[cfg(test)]
fn require_executable_filesystem(directory: &Path) -> Result<()> {
    let path = CString::new(directory.as_os_str().as_bytes())
        .context("launcher directory path contains a NUL byte")?;
    let mut filesystem = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let result = unsafe { libc::statvfs(path.as_ptr(), filesystem.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("inspect the filesystem holding {}", directory.display()));
    }
    // SAFETY: statvfs filled the structure, which it reports by returning zero.
    let filesystem = unsafe { filesystem.assume_init() };
    if filesystem.f_flag & libc::ST_NOEXEC != 0 {
        bail!(
            "{} is on a filesystem mounted without execution",
            directory.display()
        );
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn x_server_launcher(
    session: &ApplicationSession,
    interpreter: &Path,
    server: &Path,
) -> Result<String> {
    let harness = session
        .harness
        .as_ref()
        .context("local X server launch requires a sealed headless fixture")?;
    Ok(harness.x_server_launcher_script(interpreter, server))
}

#[cfg(test)]
fn hand_x11_socket_to_session(display_number: u32, session: &ApplicationSession) -> Result<()> {
    let socket = PathBuf::from(format!("{X11_SOCKET_DIRECTORY}/X{display_number}"));
    crate::broker_credentials::assign_socket_owner(&socket, session.uid)
        .with_context(|| format!("assign {} to the desktop user", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict {} to the desktop user", socket.display()))?;
    Ok(())
}

/// Verify the shared machine directory prepared by the fixed root package.
/// Existing safe administrator modes are preserved; this broker only reads it.
#[cfg(test)]
pub(super) fn ensure_x11_socket_directory(session: &ApplicationSession) -> Result<()> {
    #[cfg(test)]
    if let Some(harness) = &session.harness {
        return harness.verify_x11_socket_directory();
    }
    #[cfg(not(test))]
    let _ = session;
    crate::spawner::verify_x11_socket_directory(Path::new(X11_SOCKET_DIRECTORY))
        .context("verify the host package's machine X11 directory")
}

/// A PID as `/proc` numbers it. Every PID the broker holds came from a process
/// it started, so it always fits.
pub(super) fn process_id_of(pid: u32) -> i32 {
    i32::try_from(pid).unwrap_or(0)
}

/// Read one Linux process's parent without trusting its freely chosen command
/// name. The comm field can contain spaces and closing parentheses, so only
/// the final `)` is a reliable boundary before the state and PPID fields.
pub(super) fn process_parent_id(pid: u32) -> io::Result<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let (_, fields) = stat.rsplit_once(')').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "process stat has no comm boundary",
        )
    })?;
    fields
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "process stat has no parent"))?
        .parse::<u32>()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(super) fn untracked_process_instance(pid: u32) -> DesktopApplicationInstance {
    let start_ticks = i32::try_from(pid)
        .ok()
        .and_then(|pid_i32| {
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| crate::launcher::parse_proc_stat(pid_i32, &stat).ok())
        })
        .map_or(0, |process| process.start_time);
    DesktopApplicationInstance::Process { pid, start_ticks }
}

/// What a request is called once the desktop has decided it cannot name the
/// process behind it. Three separate failures end here and the picker shows
/// whichever one it was, so they all state it in one place.
pub(super) const UNNAMED_APPLICATION: &str = "Unknown application";

/// Diagnostics-only process label (kernel exe path or bracketed self-chosen comm); never used as an
/// identity. Privileged broker can read this for any process, even ones the desktop did not start.
pub(super) fn process_program(pid: u32) -> String {
    if let Ok(program) = fs::read_link(format!("/proc/{pid}/exe")) {
        return program.display().to_string();
    }
    fs::read_to_string(format!("/proc/{pid}/comm")).map_or_else(
        |_| "unreadable".to_owned(),
        |comm| format!("[{}]", comm.trim()),
    )
}

/// One process as the protocol carries it: its PID, and [`process_program`]
/// cut to what a consent question can hold.
pub(super) fn described_process(pid: u32) -> DesktopServiceProcess {
    DesktopServiceProcess {
        pid,
        start_ticks: process_start_ticks(pid).unwrap_or(0),
        program: bounded_program(process_program(pid)),
    }
}

/// The system-installed program file `process` runs, when the account cannot
/// have replaced it. The executable the kernel records must be the same file
/// the path names in the broker's own view, so a sandbox's private `/app` or
/// a deleted file never qualifies, and that file and every directory above it
/// must belong to root with no group or other write permission. The process
/// is read again afterwards, so a PID reused meanwhile is not attested.
///
/// This attests a file, never the code in the process: the account can start
/// that file with libraries of its own. A confined process is never attested:
/// its root and mount namespace must be the broker's own, the view every
/// ordinary launch shares, since a sandbox can run any file of the host's.
///
/// This runs on the broker's loop, so nothing is asked of a filesystem that
/// could wait on a server: a file is attested only when every mount at its
/// path and above it is of a local type ([`local_filesystem`]), which the
/// mount table under `/proc` says, and nothing on any other filesystem is
/// asked. The order is the safety: the namespace, the link, the mount table,
/// the folders from `/` downward, stopping at the first the account could
/// write, and only then the file.
pub(super) fn installed_program_file(process: &DesktopServiceProcess) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let same = |theirs: String, ours: &str| {
        let (theirs, ours) = (fs::metadata(theirs).ok()?, fs::metadata(ours).ok()?);
        Some((theirs.dev(), theirs.ino()) == (ours.dev(), ours.ino()))
    };
    // The namespace first: a process in another one is refused without its
    // root being looked at.
    if !same(format!("/proc/{}/ns/mnt", process.pid), "/proc/self/ns/mnt")?
        || !same(format!("/proc/{}/root", process.pid), "/")?
    {
        return None;
    }
    let exe = format!("/proc/{}/exe", process.pid);
    let path = fs::read_link(&exe).ok()?;
    let text = path.to_str()?.to_owned();
    if !crate::desktop_protocol::valid_installed_program(&text) {
        return None;
    }
    let table = fs::read_to_string("/proc/self/mountinfo").ok()?;
    if nonlocal_mount_on_path(&table, &path) {
        return None;
    }
    let protected = |metadata: &fs::Metadata| metadata.uid() == 0 && metadata.mode() & 0o022 == 0;
    let folders_protected = protected_folders(&path, |folder| {
        fs::symlink_metadata(folder)
            .ok()
            .map(|metadata| (metadata.uid(), metadata.mode(), metadata.is_dir()))
    });
    if !folders_protected {
        return None;
    }
    let installed = fs::symlink_metadata(&path).ok()?;
    let running = fs::metadata(&exe).ok()?;
    if !installed.is_file()
        || installed.dev() != running.dev()
        || installed.ino() != running.ino()
        || !protected(&installed)
    {
        return None;
    }
    (process.start_ticks != 0 && process_start_ticks(process.pid).ok()? == process.start_ticks)
        .then_some(text)
}

/// Checks from `/` downward that every ancestor of `path` is a root-owned directory not writable by
/// group/others. Stops at the first failure so lookup never descends into a user-controlled
/// directory where mounts could exist.
pub(super) fn protected_folders(
    path: &Path,
    mut lookup: impl FnMut(&Path) -> Option<(u32, u32, bool)>,
) -> bool {
    let mut folders = path.ancestors().skip(1).collect::<Vec<_>>();
    folders.reverse();
    folders.into_iter().all(|folder| {
        lookup(folder)
            .is_some_and(|(owner, mode, directory)| directory && owner == 0 && mode & 0o022 == 0)
    })
}

/// Allowlists local block/in-memory FSes whose reads stay in-kernel (excludes network, FUSE, VM
/// shares like `9p`/`virtiofs`/`vboxsf`/`prl_fs`, `autofs`, `overlay`/`ecryptfs`). Explicit list
/// because kernel `nodev` omits `fuseblk`/`gfs2`/`ocfs2`; sourced from host `/proc/filesystems` and
/// `modules.alias` plus `zfs`/`bcachefs` (missing one only costs remembered screen sharing).
pub(super) fn local_filesystem(filesystem: &str) -> bool {
    matches!(
        filesystem,
        "ext2" | "ext3" | "ext4" | "xfs" | "btrfs" | "f2fs" | "jfs" | "nilfs2" | "zfs" | "bcachefs"
        // Removable media and other systems' disks; `ntfs` is provided by
        // the `ntfs3` module.
        | "vfat" | "msdos" | "exfat" | "ntfs3" | "ntfs" | "hfsplus" | "iso9660" | "udf"
        // Read-only images: snaps, live media.
        | "squashfs" | "erofs" | "cramfs" | "romfs"
        | "tmpfs" | "ramfs" | "rootfs"
    )
}

/// The rows of a `/proc/<pid>/mountinfo` table: each mount point, with the
/// kernel's octal escapes decoded, and its filesystem type. `None` when any
/// line does not parse, which every caller takes as "not local".
fn mount_rows(table: &str) -> Option<Vec<(PathBuf, &str)>> {
    table
        .lines()
        .map(|line| {
            let (mount, filesystem) = line.split_once(" - ")?;
            let mount_point = mount.split(' ').nth(4)?;
            let filesystem = filesystem.split(' ').next()?;
            if filesystem.is_empty() {
                return None;
            }
            let mount_point = unescape_mount_field(mount_point)?;
            Some((
                PathBuf::from(
                    <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(mount_point),
                ),
                filesystem,
            ))
        })
        .collect()
}

/// A `mountinfo` field with the kernel's escapes, a backslash and three
/// octal digits (`\040` for a space), decoded.
fn unescape_mount_field(field: &str) -> Option<Vec<u8>> {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte != b'\\' {
            decoded.push(byte);
            index += 1;
            continue;
        }
        let digits = bytes.get(index + 1..index + 4)?;
        let value = digits.iter().try_fold(0_u32, |value, digit| {
            matches!(digit, b'0'..=b'7').then(|| value * 8 + u32::from(digit - b'0'))
        })?;
        decoded.push(u8::try_from(value).ok()?);
        index += 4;
    }
    Some(decoded)
}

/// True if `path` or any ancestor has a non-local mount (or `mountinfo` fails to parse). Checks all
/// rows, not only the deepest, because nested mounts under FUSE still traverse FUSE and `autofs`
/// entries remain beneath triggered mounts.
pub(super) fn nonlocal_mount_on_path(table: &str, path: &Path) -> bool {
    mount_rows(table).is_none_or(|rows| {
        rows.iter().any(|(mount_point, filesystem)| {
            !local_filesystem(filesystem) && path.starts_with(mount_point)
        })
    })
}

/// True if the visible `/` mount (last `/` row in `mountinfo`) is missing/non-local, any
/// `/.flatpak-info` mount is non-local, or `mountinfo` fails to parse.
pub(super) fn flatpak_identity_not_local(table: &str) -> bool {
    mount_rows(table).is_none_or(|rows| {
        let root_bad = rows
            .iter()
            .rev()
            .find(|(mount_point, _)| mount_point == Path::new("/"))
            .is_none_or(|(_, filesystem)| !local_filesystem(filesystem));
        let identity_bad = rows.iter().any(|(mount_point, filesystem)| {
            mount_point == Path::new("/.flatpak-info") && !local_filesystem(filesystem)
        });
        root_bad || identity_bad
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct VerifiedCaller {
    /// The installed program file it runs, only for a process outside every
    /// sandbox.
    pub(super) installed_program: Option<String>,
    pub(super) confined_application: Option<Box<ConfinedApplication>>,
    /// The network a Flatpak caller has, or offline for a caller that could
    /// not be read; `None` for a caller outside every sandbox and for a
    /// SeedDesk-sandboxed launch, whose own approval decides.
    pub(super) network: Option<NetworkCapability>,
}

/// Verifies a delegated service caller. For SeedDesk-sandboxed launches, `sandboxed` governs
/// because the caller on the bus is its bus proxy; otherwise `/.flatpak-info` identifies Flatpak
/// apps/network, and unreadable callers fail closed as offline (never unconfined).
pub(super) fn verified_caller(
    process: &DesktopServiceProcess,
    sandboxed: Option<ConfinedApplication>,
) -> VerifiedCaller {
    if let Some(sandboxed) = sandboxed {
        return VerifiedCaller {
            confined_application: Some(Box::new(sandboxed)),
            ..VerifiedCaller::default()
        };
    }
    let offline = VerifiedCaller {
        network: Some(NetworkCapability::None),
        ..VerifiedCaller::default()
    };
    // Only read `/.flatpak-info` via `/proc/<pid>/root` when both `/` and `/.flatpak-info` are
    // local (real Flatpaks use `bwrap`'s `tmpfs`), so this broker-loop check cannot block on
    // remote/FUSE mounts or attest a foreign root.
    match fs::read_to_string(format!("/proc/{}/mountinfo", process.pid)) {
        Ok(table) if !flatpak_identity_not_local(&table) => {}
        // Neither a Flatpak's root nor SeedDesk's: nothing is attested.
        Ok(_) => return VerifiedCaller::default(),
        // It ended before it could be read.
        Err(_) => return offline,
    }
    let same_process = || {
        process.start_ticks != 0
            && process_start_ticks(process.pid).ok() == Some(process.start_ticks)
    };
    match seeddesk_core::app_sandbox_launch::process_sandbox_identity(process.pid) {
        Ok(Some(identity)) if same_process() => VerifiedCaller {
            installed_program: None,
            confined_application: Some(Box::new(ConfinedApplication::Flatpak {
                application_id: identity.application_id,
            })),
            network: Some(if identity.network {
                NetworkCapability::Internet
            } else {
                NetworkCapability::None
            }),
        },
        Ok(None) if same_process() => VerifiedCaller {
            installed_program: installed_program_file(process),
            ..VerifiedCaller::default()
        },
        _ => offline,
    }
}

/// Sanitizes a program path for UI display (kept separate from `/proc` for direct testing): strips
/// control characters first, then trims from the front so the executable basename is preserved.
pub(super) fn bounded_program(program: String) -> String {
    let mut program = program
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    if program.len() > MAX_DESKTOP_SERVICE_PROGRAM_BYTES {
        let ellipsis = '…';
        let mut start = program.len() - (MAX_DESKTOP_SERVICE_PROGRAM_BYTES - ellipsis.len_utf8());
        while start < program.len() && !program.is_char_boundary(start) {
            start += 1;
        }
        program = format!("{ellipsis}{}", &program[start..]);
    }
    if program.is_empty() {
        // Every reachable path above yields text, but a program whose whole
        // name was control characters must still leave something sayable.
        program = "unreadable".to_owned();
    }
    program
}

/// Selects authority for a generic service call: trusts a delegated PID only when both
/// kernel-authenticated trees match the same launch instance. Otherwise falls back to a generic
/// name scoped to the peer's instance, never trusting caller-provided labels.
pub(super) fn desktop_service_identity(
    peer_pid: u32,
    delegated_pid: Option<u32>,
    peer: Option<ApplicationConnectionIdentity>,
    delegated: Option<ApplicationConnectionIdentity>,
) -> Result<ApplicationConnectionIdentity, &'static str> {
    match delegated_pid {
        None => Ok(peer.unwrap_or_else(|| ApplicationConnectionIdentity {
            application_id: UNNAMED_APPLICATION.to_owned(),
            launch_pid: peer_pid,
            instance: untracked_process_instance(peer_pid),
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
        })),
        Some(_) => match (peer, delegated) {
            (Some(peer), Some(origin)) if peer.instance == origin.instance => Ok(origin),
            (Some(_), Some(_)) => Err("delegated_origin_mismatch"),
            // Live sender authenticated on the launch's private bus whose ancestry is unavailable
            // (e.g. double-fork): name it generically while keeping authority and revocation scoped
            // to `peer`'s launch.
            (Some(peer), None) => Ok(ApplicationConnectionIdentity {
                application_id: UNNAMED_APPLICATION.to_owned(),
                launch_pid: peer.launch_pid,
                instance: peer.instance,
                launch_context: peer.launch_context,
                clipboard_without_focus: false,
                desktop_tools: false,
            }),
            // Relay header is untrusted: if the kernel peer is not a tracked launch, never let a
            // claimed PID pick another process's revocation scope even if tracked; scope fresh
            // consent to `peer_pid` only.
            (None, _) => Ok(ApplicationConnectionIdentity {
                application_id: UNNAMED_APPLICATION.to_owned(),
                launch_pid: peer_pid,
                instance: untracked_process_instance(peer_pid),
                launch_context: 0,
                clipboard_without_focus: false,
                desktop_tools: false,
            }),
        },
    }
}

/// Selects identity delegated by the active desktop generation (already verified by kernel peer PID
/// as the broker's owned worker), allowing it to relay system-service-authenticated PIDs while
/// still rejecting vanished or wrong-UID processes and independently resolving tracked launches.
pub(super) fn active_desktop_service_identity(
    delegated_pid: u32,
    delegated: Option<ApplicationConnectionIdentity>,
    session_uid: u32,
) -> Result<ApplicationConnectionIdentity, &'static str> {
    if let Some(identity) = delegated {
        return Ok(identity);
    }
    let metadata = fs::metadata(format!("/proc/{delegated_pid}"))
        .map_err(|_| "active_desktop_origin_disappeared")?;
    if metadata.uid() != session_uid {
        return Err("active_desktop_origin_user_mismatch");
    }
    let start_ticks =
        process_start_ticks(delegated_pid).map_err(|_| "active_desktop_origin_disappeared")?;
    Ok(ApplicationConnectionIdentity {
        application_id: UNNAMED_APPLICATION.to_owned(),
        launch_pid: delegated_pid,
        instance: DesktopApplicationInstance::Process {
            pid: delegated_pid,
            start_ticks,
        },
        launch_context: 0,
        clipboard_without_focus: false,
        desktop_tools: false,
    })
}

pub(super) fn process_start_ticks(pid: u32) -> io::Result<u64> {
    process_state_and_start_ticks(pid).map(|(_, start_ticks)| start_ticks)
}

pub(super) fn process_state_and_start_ticks(pid: u32) -> io::Result<(char, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let (_, fields) = stat.rsplit_once(')').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "process stat has no comm boundary",
        )
    })?;
    let mut fields = fields.split_whitespace();
    let state = fields
        .next()
        .filter(|state| state.len() == 1)
        .and_then(|state| state.chars().next())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "process stat has no state"))?;
    // State is field 3, already consumed; starttime's field 22 is now index 18.
    let start_ticks = fields
        .nth(18)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "process stat has no starttime"))?
        .parse::<u64>()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok((state, start_ticks))
}

/// The process and its parents, nearest first. Process trees are shallow in
/// practice; the bound and cycle check make a damaged or racing `/proc` view
/// fail closed instead of monopolizing the compositor event loop.
pub(super) fn process_ancestry(mut pid: u32) -> Vec<u32> {
    let mut ancestry = Vec::new();
    let mut visited = BTreeSet::new();
    for _ in 0..256 {
        if pid == 0 || !visited.insert(pid) {
            break;
        }
        ancestry.push(pid);
        if pid == 1 {
            break;
        }
        let Ok(parent) = process_parent_id(pid) else {
            break;
        };
        pid = parent;
    }
    ancestry
}

fn process_group_id(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    let group = unsafe { libc::getpgid(process_id_of(pid)) };
    if group > 0 {
        u32::try_from(group).ok()
    } else {
        None
    }
}

/// True if `pid` remains in the launch's original process group (`pgid == launch_pid`). Narrower
/// than tree ancestry so descendants creating their own groups (e.g. providers, build sandboxes)
/// cannot report app diagnostics.
pub(super) fn process_is_launch_group_member(pid: u32, launch_pid: u32) -> bool {
    launch_pid != 0 && process_group_id(pid) == Some(launch_pid)
}

/// Two bounded ancestry chains linking a process to a launch: direct parent ancestry, plus its
/// process-group leader's ancestry for private-bus-activated services that reparent to PID 1 while
/// staying anchored in a launch-descendant pgrp.
pub(super) struct ProcessLaunchLineage {
    pub(super) ancestry: Vec<u32>,
    pub(super) process_group: Option<u32>,
    pub(super) process_group_ancestry: Vec<u32>,
}

impl ProcessLaunchLineage {
    pub(super) fn read(pid: u32) -> Self {
        let ancestry = process_ancestry(pid);
        let process_group = process_group_id(pid);
        let process_group_ancestry = process_group
            .filter(|group| !ancestry.contains(group))
            .map(process_ancestry)
            .unwrap_or_default();
        Self {
            ancestry,
            process_group,
            process_group_ancestry,
        }
    }

    pub(super) fn belongs_to(&self, launch_pid: u32) -> bool {
        launch_pid != 0
            && (self.ancestry.contains(&launch_pid)
                || self.process_group == Some(launch_pid)
                || self.process_group_ancestry.contains(&launch_pid))
    }
}

pub(super) fn process_belongs_to_launch(pid: u32, launch_pid: u32) -> bool {
    ProcessLaunchLineage::read(pid).belongs_to(launch_pid)
}

/// Authenticate an X client's self-declared PID against the launch tree the
/// broker owns. A missing or unrelated claim resolves only to that launch
/// root; client-controlled X properties never select an arbitrary process.
pub(super) fn authenticated_x11_window_pid(claimed_pid: Option<u32>, launch_pid: u32) -> u32 {
    claimed_pid
        .filter(|pid| process_belongs_to_launch(*pid, launch_pid))
        .unwrap_or(launch_pid)
}

#[cfg(test)]
pub(super) fn process_descends_from(pid: u32, ancestor: u32) -> bool {
    ancestor != 0 && process_ancestry(pid).contains(&ancestor)
}

impl XWaylandShellHandler for Runtime {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        XWaylandShellHandler::xwayland_shell_state(&mut self.wayland)
    }

    fn surface_associated(&mut self, xwm: XwmId, surface: WlSurface, window: X11Surface) {
        self.wayland.surface_associated(xwm, surface, window);
    }
}

/// Bridges X11 WM events from the event loop's second connection into `self.wayland` (single owner
/// of window semantics), then forwards client events to the generation just as the Wayland display
/// source does.
impl XwmHandler for Runtime {
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
        self.wayland.xwm_state(xwm)
    }

    fn try_xwm_state(&mut self, xwm: XwmId) -> Option<&mut X11Wm> {
        self.wayland.try_xwm_state(xwm)
    }

    fn new_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.new_window(xwm, window);
    }

    fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.new_override_redirect_window(xwm, window);
    }

    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.map_window_request(xwm, window);
        // An X11 window is adopted from its own server's event source, which
        // the Wayland dispatch that answers for a new toplevel never reaches.
        self.place_what_clients_brought();
        self.forward_client_events();
    }

    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.mapped_override_redirect_window(xwm, window);
    }

    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.unmapped_window(xwm, window);
    }

    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.destroyed_window(xwm, window);
    }

    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        self.wayland.property_notify(xwm, window, property);
    }

    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
        reorder: Option<Reorder>,
    ) {
        self.wayland
            .configure_request(xwm, window, x, y, width, height, reorder);
    }

    fn configure_notify(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        geometry: SmithayRectangle<i32, Logical>,
        above: Option<u32>,
    ) {
        self.wayland.configure_notify(xwm, window, geometry, above);
    }

    fn maximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        XwmHandler::maximize_request(&mut self.wayland, xwm, window);
        self.forward_client_window_requests();
    }

    fn unmaximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        XwmHandler::unmaximize_request(&mut self.wayland, xwm, window);
        self.forward_client_window_requests();
    }

    fn fullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        XwmHandler::fullscreen_request(&mut self.wayland, xwm, window);
        self.forward_client_window_requests();
    }

    fn unfullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        XwmHandler::unfullscreen_request(&mut self.wayland, xwm, window);
        self.forward_client_window_requests();
    }

    fn minimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        XwmHandler::minimize_request(&mut self.wayland, xwm, window);
        self.forward_client_window_requests();
    }

    fn unminimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        self.wayland.unminimize_request(xwm, window);
        self.forward_client_window_requests();
    }

    fn resize_request(&mut self, xwm: XwmId, window: X11Surface, button: u32, edge: ResizeEdge) {
        XwmHandler::resize_request(&mut self.wayland, xwm, window, button, edge);
    }

    fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32) {
        XwmHandler::move_request(&mut self.wayland, xwm, window, button);
        self.forward_client_window_requests();
    }

    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        self.wayland.allow_selection_access(xwm, selection)
    }

    fn send_selection(
        &mut self,
        xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        XwmHandler::send_selection(&mut self.wayland, xwm, selection, mime_type, fd);
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        XwmHandler::new_selection(&mut self.wayland, xwm, selection, mime_types);
    }

    fn selection_owner_changed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        XwmHandler::selection_owner_changed(&mut self.wayland, xwm, selection);
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        XwmHandler::cleared_selection(&mut self.wayland, xwm, selection);
    }

    fn selection_source_destroyed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        XwmHandler::selection_source_destroyed(&mut self.wayland, xwm, selection);
    }

    /// The last thing one X server's window manager ever reports. Nothing more
    /// can arrive for it, so this is the one moment the manager can be dropped
    /// without leaving a queued event with nowhere to go.
    fn disconnected(&mut self, xwm: XwmId) {
        let ended = self.x_server_held_up_desktop(xwm);
        self.wayland.disconnected(xwm);
        self.retire_xwayland_instance(xwm);
        if let Some((name, reason)) = ended {
            self.tell_x_server_held_up_desktop(&name, reason);
        }
    }
}

impl Runtime {
    pub(super) fn accepted_service_relay_image(&mut self) -> Result<Arc<File>> {
        let status = self.wayland.desktop.try_wait()?;
        pin_service_relay_image(status, || self.wayland.desktop.worker_identity())
    }

    pub(super) fn start_remote_helper(
        &mut self,
        serial: u64,
        application: ActiveApplication,
        parameters: BTreeMap<String, Vec<u8>>,
        start: ApplicationStart,
        complete: impl FnOnce(&mut Runtime, Result<RemoteHelper>) + 'static,
    ) -> Result<()> {
        let context = self
            .remote_launch_context(serial)
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?;
        self.launch_worker(
            application.registry_directories(),
            move || context.helper(application, parameters, start),
            complete,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_cancellable_remote_helper(
        &mut self,
        serial: u64,
        application: ActiveApplication,
        parameters: BTreeMap<String, Vec<u8>>,
        start: ApplicationStart,
        cancel: Arc<seeddesk_wait::Flag>,
        selection: Vec<(String, String)>,
        complete: impl FnOnce(&mut Runtime, Result<RemoteHelper>) + 'static,
    ) -> Result<()> {
        let mut context = self
            .remote_launch_context(serial)
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?;
        // A launch's own device choice joins the session's selection, which
        // the broker owns and no registry entry can override.
        context.gpu_environment.extend(selection);
        self.launch_worker(
            application.registry_directories(),
            move || {
                crate::spawner::with_cancellation(cancel, || {
                    context.helper(application, parameters, start)
                })
            },
            complete,
        )
    }
    pub(super) fn adopt_remote_helper(
        &mut self,
        mut helper: RemoteHelper,
    ) -> (PathBuf, LaunchWorkspace, StartedApplication) {
        let workspace = helper.preparation.workspace.take().unwrap();
        let started = helper.started.take().unwrap();
        if let Some(serial) = workspace.network_launch {
            self.application_network.process_started(
                serial,
                started.child.id(),
                process_start_ticks(started.child.id()).unwrap_or(0),
            );
        }
        (workspace.runtime_directory.clone(), workspace, started)
    }
    /// Offloads potentially blocking launch calls to a worker while the completion source never
    /// issues root requests. Result and admission slot stay owned until the compositor receives
    /// them, releasing the slot before completion can admit the next worker.
    pub(super) fn launch_worker<T: Send + 'static>(
        &mut self,
        registry: impl IntoIterator<Item = PathBuf>,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Runtime, T) + 'static,
    ) -> Result<()> {
        let slot = BrokerLaunchSlot::claim()?;
        self.launch_worker_in_slot(slot, registry, work, complete)
    }

    fn launch_worker_in_slot<T: Send + 'static>(
        &mut self,
        slot: BrokerLaunchSlot,
        registry: impl IntoIterator<Item = PathBuf>,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut Runtime, T) + 'static,
    ) -> Result<()> {
        let (sender, registered) = self
            .register_launch_completion(registry, complete)
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?;
        if let Err(error) = thread::Builder::new()
            .name("seeddesk-launch".to_owned())
            .spawn(move || {
                let result = work();
                let _ = sender.send((slot, result));
            })
        {
            self.loop_handle.remove(registered);
            self.pending_launch_completions
                .retain(|pending| *pending != registered);
            self.resume_startup_service_calls(false);
            self.pending_launch_registry_directories
                .retain(|(pending, _)| *pending != registered);
            return Err(error)
                .context("start the program-launch worker")
                .context(LaunchFailureCause(
                    ApplicationLaunchFailureKind::PreparationFailed,
                ));
        }
        Ok(())
    }

    pub(super) fn register_launch_completion<T: Send + 'static>(
        &mut self,
        registry: impl IntoIterator<Item = PathBuf>,
        complete: impl FnOnce(&mut Runtime, T) + 'static,
    ) -> Result<(channel::Sender<(BrokerLaunchSlot, T)>, RegistrationToken)> {
        let (sender, source) = channel::channel::<(BrokerLaunchSlot, T)>();
        let token = std::rc::Rc::new(std::cell::Cell::new(None));
        let callback_token = token.clone();
        let mut complete = Some(complete);
        let registered = self
            .loop_handle
            .insert_source(source, move |event, _, runtime| {
                let reconciling = runtime.registry_image_lifecycle.active;
                match event {
                    ChannelEvent::Msg((slot, result)) => {
                        drop(slot);
                        if let Some(complete) = complete.take() {
                            complete(runtime, result);
                        }
                    }
                    ChannelEvent::Closed => {
                        complete = None;
                    }
                }
                if let Some(token) = callback_token.take() {
                    runtime
                        .pending_launch_registry_directories
                        .retain(|(pending, _)| *pending != token);
                    runtime.loop_handle.remove(token);
                    runtime
                        .pending_launch_completions
                        .retain(|pending| *pending != token);
                    runtime.resume_startup_service_calls(false);
                    if !reconciling {
                        runtime.cleanup_retired_application_directories();
                    }
                    runtime.maybe_reload_desktop();
                }
            })
            .map_err(|error| anyhow!("insert program-start completion: {error}"))?;
        token.set(Some(registered));
        self.pending_launch_completions.push(registered);
        self.pending_launch_registry_directories.extend(
            registry
                .into_iter()
                .map(|directory| (registered, directory)),
        );
        Ok((sender, registered))
    }

    pub(super) fn remote_launch_context(&mut self, serial: u64) -> Result<RemoteLaunchContext> {
        let login = self
            .login_session
            .as_ref()
            .context("launch has no adopted login destination")?;
        // Without its own cgroup, fall back to the login's delegated parent group: the account
        // cannot place programs in the login scope itself, and `seeddesk` holds none once it
        // delegates memory control to children (protected login).
        let delegated = login
            .cgroup_procs()
            .parent()
            .unwrap_or(Path::new("/"))
            .join(super::application_network::DELEGATED_GROUP)
            .join(super::application_network::APPLICATION_CONTROL_GROUP)
            .join("cgroup.procs");
        let group = self
            .application_network
            .plan_launch(login.cgroup_procs(), serial);
        let mut context = self.remote_context(LaunchDestination::Ordinary(delegated), None);
        context.group = group;
        Ok(context)
    }
    fn remote_context_for_workspace(
        &self,
        workspace: &LaunchWorkspace,
    ) -> Result<RemoteLaunchContext> {
        Ok(self.remote_context(
            LaunchDestination::Ordinary(
                workspace
                    .control_group
                    .clone()
                    .context("launch has no adopted login destination")?,
            ),
            workspace.network_launch,
        ))
    }
    fn remote_context(
        &self,
        destination: LaunchDestination,
        network_launch: Option<u64>,
    ) -> RemoteLaunchContext {
        RemoteLaunchContext {
            session: self.application_session.clone(),
            host: self.application_host.clone(),
            gpu_environment: self.gpu_policy.environment.clone(),
            destination,
            network_launch,
            group: None,
            session_control_notify: self.application_session_control_notify.clone(),
            idle_inhibitor_socket: self.application_idle_inhibitor_socket.clone(),
            network_accounting: self.application_network.publication().to_owned(),
            process_io_accounting: self.process_io.publication().to_owned(),
            background_work_available: crate::privileged_service::background_ready_for(
                self.application_session.uid,
            ),
            x_input_method: self
                .wayland
                .desktop_keyboard
                .input_method
                .policy
                .application_id
                .is_some(),
            input_method_environment: self
                .wayland
                .desktop_keyboard
                .input_method
                .policy
                .launch_environment
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            leases: self.executable_leases.clone(),
            running: self.running.clone(),
            granted_hid_nodes: self.hid_access.granted_nodes(),
        }
    }

    /// Listens on the socket bound for the launch `instance`: every
    /// connection accepted on it belongs to that launch.
    pub(super) fn insert_prepared_wayland_listener(
        &mut self,
        path: PathBuf,
        listener: UnixListener,
        instance: DesktopApplicationInstance,
    ) -> Result<RegistrationToken> {
        listener.set_nonblocking(true)?;
        let token = insert_wayland_listener(
            &self.loop_handle,
            listener,
            WaylandSocketOrigin::Launch(instance),
        )
        .context("insert this launch's Wayland listener")?;
        info!(event = "launch_wayland_socket_bound", path = %path.display());
        Ok(token)
    }
    /// The account broker retains the host namespace throughout its lifetime.
    pub(super) fn as_the_machine_names_it(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// Unregisters session resources for a finished launch. Mount namespace teardown is
    /// intentionally omitted: the kernel destroys it and all its mounts once its last fd and
    /// process exit.
    pub(super) fn retire_launch_workspace(&mut self, workspace: &LaunchWorkspace) {
        if let Some(source) = workspace.wayland_source {
            self.remove_listener(source);
        }
    }

    /// Combines the generation's HID devices with those declared by running or `extra` sandboxed
    /// apps; sandboxed app devices are opened solely through the validating root service (or not at
    /// all).
    pub(super) fn effective_session_hid_devices(
        &self,
        extra: &[crate::desktop_protocol::SessionHidDevice],
    ) -> Vec<crate::desktop_protocol::SessionHidDevice> {
        let session = &self.wayland.desktop.manifest.policy.session_hid_devices;
        if !self.hid_access.checks_devices() {
            return hardware_state::hid::merge_session_hid_devices(session, []);
        }
        let running = self
            .application_children
            .iter()
            .filter_map(|child| child.sandbox.as_ref())
            .flat_map(|sandbox| sandbox.hid_devices.iter().copied());
        hardware_state::hid::merge_session_hid_devices(
            session,
            running.chain(extra.iter().copied()),
        )
    }

    /// Checks whether the user chose `path` for the launch (requires user input: desktop input,
    /// unconfined app request after window input or via its token, or unconfined launch relaying
    /// its own user-chosen path). Sandboxed requests qualify only via a fresh chooser-confirmation
    /// token from an unconfined app on its own window.
    fn person_chose_launch_path(
        &self,
        source: &LaunchActivationSource,
        activation: Option<&PreparedActivation>,
        person_input: bool,
        path: &[u8],
    ) -> bool {
        let unconfined = |application_id: &str| {
            self.application_registry
                .applications
                .get(application_id)
                .is_some_and(|application| {
                    !application
                        .app_sandbox
                        .as_ref()
                        .is_some_and(application_sandbox::ApplicationSandboxMetadata::is_confined)
                })
        };
        let request = match source {
            LaunchActivationSource::Desktop => return person_input,
            LaunchActivationSource::Background => return false,
            LaunchActivationSource::DesktopServiceRequest { request }
            | LaunchActivationSource::DesktopServiceRequestWithToken { request, .. } => *request,
        };
        let Some(pending) = self
            .desktop_service_requests
            .iter()
            .find(|pending| pending.request == request && !pending.transport_retired)
        else {
            return false;
        };
        let requester = self
            .application_children
            .iter()
            .find(|child| child.instance == pending.application_instance);
        let chosen_in_unconfined = activation
            .and_then(PreparedActivation::chosen_in)
            .is_some_and(unconfined);
        if pending.confined_caller
            || requester
                .is_some_and(|child| child.sandbox.is_some() || !unconfined(&child.application_id))
        {
            // Sandboxed apps only get user-chosen path trust via an unshared token requested by an
            // unconfined app on its own window (chooser confirmation); handed-back launch tokens,
            // sibling tokens, or Flatpak-named window input never count.
            return chosen_in_unconfined
                && activation.is_some_and(PreparedActivation::is_fresh_client_token);
        }
        if chosen_in_unconfined {
            return true;
        }
        requester.is_some_and(|child| {
            unconfined(&child.application_id) && child.person_chosen_path.as_deref() == Some(path)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_application_with_executable(
        &mut self,
        application_id: String,
        placement: LaunchPlacement,
        parameters: BTreeMap<String, Vec<u8>>,
        activation_target: LaunchActivationTarget,
        activation_source: LaunchActivationSource,
        launch_context: u64,
        service_context: crate::desktop_protocol::ApplicationServiceContext,
        clipboard_without_focus: bool,
        desktop_tools: bool,
        required_executable: Option<crate::desktop_protocol::ExecutableLeaseRef>,
        image_declaration: Option<seeddesk_core::launch_image::LaunchImageDeclaration>,
        kept_open_paths: Vec<crate::desktop_protocol::KeptOpenPath>,
    ) -> Result<()> {
        let _span = performance::span(Phase::ApplicationSpawn);
        if image_declaration.is_some() && self.registry_image_lifecycle.active {
            ensure!(
                self.registry_image_lifecycle.deferred.len() < MAX_DEFERRED_IMAGE_LAUNCHES,
                "declared program startup is busy; try again once registry preparation finishes"
            );
            self.registry_image_lifecycle
                .deferred
                .push_back(DeferredImageLaunch {
                    directories: Vec::new(),
                    image: None,
                    resume: Box::new(move |runtime| {
                        let failed_id = application_id.clone();
                        let failed_reference = required_executable.clone();
                        if let Err(error) = runtime.spawn_application_with_executable(
                            application_id,
                            placement,
                            parameters,
                            activation_target,
                            activation_source,
                            launch_context,
                            service_context,
                            clipboard_without_focus,
                            desktop_tools,
                            required_executable,
                            image_declaration,
                            kept_open_paths,
                        ) {
                            runtime.report_application_launch_failure(
                                &failed_id,
                                launch_context,
                                failed_reference.as_ref(),
                                &error,
                            );
                        }
                    }),
                });
            return Ok(());
        }
        if let Some(reference) = &required_executable {
            self.executable_leases.require_dispatched(reference)?;
        }
        // Before any of the work, because the wait being measured is the one
        // that started when the desktop asked rather than when the broker got
        // as far as the process.
        let requested = crate::clock::measurement();
        let application = self
            .application_registry
            .applications
            .get(&application_id)
            .with_context(|| {
                format!("active generation requested undeclared application {application_id:?}")
            })
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::UnknownApplication,
            ))?
            .clone();
        let asked_image = image_declaration.clone();
        let image_preparation = launch_images::LaunchImagePreparation::snapshot(
            image_declaration,
            &self.application_registry,
        )?
        .map(|preparation| preparation.with_launch_spec(application.spec.clone()));
        let relay_launcher = crate::desktop_protocol::is_service_relay_launcher(
            &self.wayland.desktop.manifest,
            &application.spec,
        );
        // The registry entry is what says which runtime values this
        // application has a place for, so the launch is measured against that
        // entry rather than against the generation's word about it.
        validate_launch_parameters(&application.spec, &parameters)?;
        validate_launch_activation_target(&activation_target)?;
        validate_launch_activation_source(&activation_source)?;
        let measurement_key = launch_measurement_key(&application_id, &activation_target);
        let asked_target = activation_target.clone();
        let activation = match &activation_source {
            LaunchActivationSource::Desktop => Some(WaylandState::desktop_launch_activation(
                &application_id,
                activation_target,
            )),
            LaunchActivationSource::DesktopServiceRequest { request } => {
                let origin = self
                    .desktop_service_requests
                    .iter()
                    .find(|pending| pending.request == *request && !pending.transport_retired)
                    .map(|pending| (pending.application_id.clone(), pending.application_instance));
                origin.and_then(|(source_application, source_instance)| {
                    self.wayland.application_service_activation(
                        &source_application,
                        source_instance,
                        &application_id,
                        activation_target,
                    )
                })
            }
            LaunchActivationSource::DesktopServiceRequestWithToken { request, token } => self
                .desktop_service_requests
                .iter()
                .any(|pending| pending.request == *request && !pending.transport_retired)
                .then(|| self.wayland.forwarded_service_activation(token))
                .flatten(),
            LaunchActivationSource::Background => None,
        };
        // Sandboxed apps only receive user-chosen open paths, never self-requested ones; recording
        // the chosen path on the launch lets its file-opener helper forward that exact path.
        let mut placement = placement;
        if let Some(path) =
            parameters.get(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
        {
            placement.person_input = self.person_chose_launch_path(
                &activation_source,
                activation.as_ref(),
                placement.person_input,
                path,
            );
        }
        if parameters.contains_key(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
            && application
                .app_sandbox
                .as_ref()
                .is_some_and(application_sandbox::ApplicationSandboxMetadata::is_confined)
            && !placement.person_input
        {
            bail!(
                "SeedDesk gives a sandboxed app a file only when you choose it yourself. Open the file from File Explorer or the desktop, or choose the app with Open with."
            );
        }
        self.prepare_accepted_launch(
            AcceptedLaunch {
                application_id,
                application,
                image_declaration: asked_image,
                relay_launcher,
                required_executable,
                service_context,
                launch_context,
                clipboard_without_focus,
                desktop_tools,
                parameters,
                activation_target: asked_target,
                #[cfg(test)]
                activation_source,
                activation,
                placement,
                requested,
                measurement_key,
                confirmed_open_path: None,
                kept_open_paths,
            },
            image_preparation,
        )
    }

    /// Prepares the sandbox and process of a launch the broker accepted, and
    /// starts it. One opened on a path that leads through a link root alone
    /// could not have placed, or touches SeedDesk's own places, waits for the
    /// person's answer instead ([`Self::ask_about_open_path`]).
    fn prepare_accepted_launch(
        &mut self,
        accepted: AcceptedLaunch,
        image_preparation: Option<launch_images::LaunchImagePreparation>,
    ) -> Result<()> {
        // Only a sandboxed launch opened on a path can come to wait for the
        // person's answer.
        let asked = (accepted
            .application
            .app_sandbox
            .as_ref()
            .is_some_and(application_sandbox::ApplicationSandboxMetadata::is_confined)
            && (accepted
                .parameters
                .contains_key(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
                || accepted.parameters.contains_key("open_path")))
        .then(|| accepted.clone());
        let AcceptedLaunch {
            application_id,
            application,
            image_declaration: _,
            relay_launcher,
            required_executable,
            service_context,
            launch_context,
            clipboard_without_focus,
            desktop_tools,
            parameters,
            activation_target,
            #[cfg(test)]
            activation_source,
            activation,
            placement,
            requested,
            measurement_key,
            confirmed_open_path,
            kept_open_paths,
        } = accepted;
        // Only the headless harness records the target here; the process's
        // activation already carries it.
        #[cfg(not(test))]
        let _ = activation_target;
        // The headless session harness starts no program: everything before
        // this is the product's decision about this launch, and the harness
        // records it in place of what follows.
        #[cfg(test)]
        if self.launch_stub.is_some() {
            if let (Some(asked_launch), Some(places)) =
                (asked, self.harness_open_path_places.clone())
            {
                if let Some(raw) = parameters
                    .get(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
                    .or_else(|| parameters.get("open_path"))
                {
                    if let Err(error) = application_sandbox::walk_open_path(
                        raw,
                        &self.application_session.home,
                        confirmed_open_path.as_deref(),
                        &places,
                        &kept_open_paths,
                    ) {
                        if let Some(question) = error.chain().find_map(|cause| {
                            cause.downcast_ref::<application_sandbox::OpenPathQuestion>()
                        }) {
                            self.ask_about_open_path(asked_launch, question.clone());
                            return Ok(());
                        }
                        return Err(error);
                    }
                }
            }
            let environment = declared_environment(
                &application,
                &self.application_session.home,
                &self.application_host.project_root,
                &parameters,
            )
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
            let arguments = application
                .spec
                .arguments
                .iter()
                .filter_map(|argument| {
                    expanded_application_value(
                        argument,
                        &self.application_session.home,
                        &self.application_host.project_root,
                        &parameters,
                    )
                })
                .collect();
            let stubbed = headless::launches::StubbedLaunch {
                image_declaration: None,
                environment,
                arguments,
                application,
                placement,
                parameters,
                activation_target,
                activation_source,
                launch_context,
                service_context,
                clipboard_without_focus,
                desktop_tools,
                activation,
            };
            if let Some(preparation) = image_preparation {
                let directories = application_image_directories(
                    &stubbed.application,
                    preparation.registry_directory(),
                );
                let failed_id = application_id.clone();
                let failed_reference = required_executable.clone();
                return self.launch_worker(
                    directories,
                    move || preparation.prepare_for_launch(),
                    move |runtime, result| {
                        let result = result.and_then(|image| {
                            if let Some(image) = &image {
                                image.ensure_consistent()?;
                            }
                            runtime.stand_in_for_launch(headless::launches::StubbedLaunch {
                                image_declaration: image,
                                ..stubbed
                            })
                        });
                        if let Err(error) = result {
                            runtime.report_application_launch_failure(
                                &failed_id,
                                launch_context,
                                failed_reference.as_ref(),
                                &error,
                            );
                        }
                    },
                );
            }
            return self.stand_in_for_launch(stubbed);
        }
        let service_relay_image =
            self.accepted_service_relay_image()
                .context(LaunchFailureCause(
                    ApplicationLaunchFailureKind::PreparationFailed,
                ))?;
        // Preserve attempt-before-spawn ordering inside this measured launch
        // turn. The worker owns every service call; one overall deadline bounds
        // waiting for its reconcile, and unchanged nodes make no root request.
        let app_hid = application
            .app_sandbox
            .as_ref()
            .filter(|sandbox| sandbox.is_confined())
            .map(application_sandbox::ApplicationSandboxMetadata::hid_devices)
            .unwrap_or_default();
        let allowed_hid = self.effective_session_hid_devices(&app_hid);
        self.hid_access.refresh_before_launch(&allowed_hid);
        // Before anything is started, because the X server and the application
        // are two processes of one launch and both are pointed at it.
        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);

        let mut context = self
            .remote_launch_context(serial)
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::PreparationFailed,
            ))?;
        let refusal = self.xwayland_refusal.clone();
        let wants_x = application.spec.display_server == ApplicationDisplayServer::XWayland;
        let worker_application_id = application_id.clone();
        let failed_reference = required_executable.clone();
        let failed_application_id = application_id.clone();
        let preparing_application = application.clone();
        let preparing_parameters = parameters.clone();
        let registry_directories = application_image_directories(
            &application,
            image_preparation
                .as_ref()
                .and_then(|image| image.registry_directory()),
        );
        self.launch_worker(registry_directories, move || -> Result<(RemotePreparation, Option<Arc<launch_images::RetainedLaunchImage>>)> {
                let image_declaration = image_preparation.map(|image| image.prepare_for_launch()).transpose()?.flatten();
                let mut prepared = context.prepare(&preparing_application, &preparing_parameters, LaunchDraws::Yes, confirmed_open_path.as_deref(), &kept_open_paths).context(LaunchFailureCause(ApplicationLaunchFailureKind::PreparationFailed))?;
                let runtime = &prepared.workspace.as_ref().unwrap().runtime_directory;
                if wants_x {
                    let server = match refusal {
                        Some(refusal) => Err(anyhow!("application {worker_application_id:?} asked for an X display, and this session has no usable managed X server: {refusal}")),
                        None => context.prepare_x_server(runtime),
                    };
                    match server {
                        Ok(server) => prepared.x_server = Some(server),
                        Err(error) => error!(event = "xwayland_start_failed", application_id = %worker_application_id,
                            error = %format_args!("{error:#}"), "the application starts with no X display, so X11 clients it starts cannot connect"),
                    }
                }
                Ok((prepared, image_declaration))
            }, move |runtime, result| {
                let result = (|| -> Result<()> {
                    let (mut prepared, image_declaration) = result?;
                    ensure!(runtime.running.load(Ordering::Acquire), "the desktop session ended before program startup");
                    if let Some(reference) = &required_executable { runtime.executable_leases.require_dispatched(reference)?; }
                    let workspace = prepared.workspace.as_ref().unwrap();
                    let x_display = prepared.x_server.take().map(|prepared_server| {
                        let PreparedXServer { display, xwayland, handoff, process, server_pid } = prepared_server;
                        let (server, client) = xwayland.adopt(&runtime.wayland.display_handle)?;
                        runtime.wayland.charge_x_server_to(&client, &application_id, DesktopApplicationInstance::Launch { serial });
                        let launch = XLaunch { runtime_directory: workspace.runtime_directory.clone(),
                            control_group: workspace.control_group.clone(), handoff: Some(handoff) };
                        runtime.retain_prepared_xwayland(&application_id, placement, launch_context, &workspace.namespace, launch, display, server, client, process, server_pid)
                    }).transpose()?;
                    let workspace = prepared.workspace.take().unwrap();
                    let sandbox = prepared.sandbox.take();
                    let launch = PendingLaunch {
                        image_declaration,
                        relay_launcher,
                        service_relay_image,
                        required_executable, service_context, application_id, instance: DesktopApplicationInstance::Launch { serial },
                        launch_context, clipboard_without_focus, desktop_tools, application, parameters, activation, placement,
                        runtime_directory: workspace.runtime_directory.clone(), workspace, listener: prepared.listener.take(), requested, measurement_key, sandbox,
                    };
                    runtime.register_launch_origin(&launch);
                    if let Some(display) = x_display { runtime.hold_launch_for_x_display(launch, display); Ok(()) }
                    else { runtime.start_application_process(launch, None) }
                })();
                if let Err(error) = result {
                    match (error.chain().find_map(|cause| cause.downcast_ref::<application_sandbox::OpenPathQuestion>()), asked) {
                        (Some(question), Some(asked)) => runtime.ask_about_open_path(asked, question.clone()),
                        _ => runtime.report_application_launch_failure(&failed_application_id, launch_context, failed_reference.as_ref(), &error),
                    }
                }
            })
    }

    fn register_launch_origin(&mut self, launch: &PendingLaunch) {
        if let Some(origin) = launch
            .activation
            .as_ref()
            .and_then(PreparedActivation::remote_origin)
        {
            if self.wayland.window_launch_origins.len() < crate::window_access::MAX_WINDOWS {
                self.wayland
                    .window_launch_origins
                    .insert(launch.instance, origin);
            }
        }
    }
    pub(super) fn report_application_launch_failure(
        &mut self,
        application_id: &str,
        launch_context: u64,
        reference: Option<&crate::desktop_protocol::ExecutableLeaseRef>,
        error: &anyhow::Error,
    ) {
        error!(event = "application_launch_failed", %application_id, error = %format_args!("{error:#}"));
        #[cfg(test)]
        if let Some(stub) = self.launch_stub.as_mut() {
            stub.refuse(application_id, error);
        }
        if let Some(reference) = reference {
            self.failed_required_executable(reference, error);
        } else {
            // Only the typed cause crosses to the generation; the full chain
            // above remains diagnostic. Reporting never reenters the shell.
            let reason = application_launch_failure_kind(error);
            self.dispatch_desktop_event(DesktopEvent::ApplicationLaunchFailed {
                application_id: application_id.to_owned(),
                launch_context,
                reason,
                detail: None,
            });
        }
    }

    /// Holds `launch`, whose opened path waits on `question` (a link,
    /// SeedDesk's own places, or both), until the person answers. The desktop
    /// asks them; nothing opens without their yes. The oldest question still
    /// unanswered is given up when too many wait.
    fn ask_about_open_path(
        &mut self,
        launch: AcceptedLaunch,
        question: application_sandbox::OpenPathQuestion,
    ) {
        while self.open_path_link_questions.waiting.len()
            >= crate::desktop_protocol::MAX_OPEN_PATH_LINK_QUESTIONS
        {
            if let Some(given_up) = self.open_path_link_questions.waiting.pop_front() {
                self.end_launch_unopened(&given_up.launch, "open_path_link_question_given_up");
            }
        }
        let own_files = question.own_files.as_ref().map(|standing| {
            let sandbox_id = launch
                .application
                .app_sandbox
                .as_ref()
                .map(application_sandbox::ApplicationSandboxMetadata::flatpak_app_id)
                .unwrap_or_default();
            crate::desktop_protocol::OwnFilesAsk {
                standing: standing.clone(),
                write: question.write,
                sandbox_id,
            }
        });
        let questions = &mut self.open_path_link_questions;
        questions.next = questions.next.wrapping_add(1).max(1);
        info!(
            event = "open_path_link_question",
            question = questions.next,
            application_id = %launch.application_id,
            link = question.link.is_some(),
            own_files = ?question.own_files,
            write = question.write,
            "the launch waits for the person's answer before opening its path"
        );
        let event = DesktopEvent::LaunchWaitsForAnswer {
            application_id: launch.application_id.clone(),
            launch_context: launch.launch_context,
        };
        questions.waiting.push_back(WaitingLinkLaunch {
            question: questions.next,
            target: question.target,
            link: question.link.is_some(),
            own_files,
            launch,
        });
        self.publish_open_path_links();
        self.dispatch_desktop_event(event);
    }

    fn publish_open_path_links(&mut self) {
        self.wayland.open_path_links = self
            .open_path_link_questions
            .waiting
            .iter()
            .map(|waiting| crate::desktop_protocol::OpenPathLinkQuestion {
                id: waiting.question,
                application_id: waiting.launch.application_id.clone(),
                requested: waiting
                    .launch
                    .parameters
                    .get(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
                    .or_else(|| waiting.launch.parameters.get("open_path"))
                    .cloned()
                    .unwrap_or_default(),
                target: waiting.target.as_os_str().as_bytes().to_vec(),
                link: waiting.link,
                own_files: waiting.own_files.clone(),
            })
            .collect();
        self.wayland.open_path_links_changed = true;
    }

    /// Ends a launch that waited for an answer and opens nothing, giving back
    /// the executable it was to run.
    fn end_launch_unopened(&mut self, launch: &AcceptedLaunch, event: &'static str) {
        info!(event, application_id = %launch.application_id, "nothing is opened");
        if let Some(reference) = &launch.required_executable {
            self.failed_required_executable(
                reference,
                &anyhow!("the launch ended before it opened anything"),
            );
        }
    }

    /// Test-only hook for the headless harness (which prepares no sandbox) to place a launch into
    /// the waiting-for-link-confirmation state.
    #[cfg(test)]
    pub(super) fn wait_on_open_path_link_for_harness(
        &mut self,
        application_id: &str,
        requested: &Path,
        target: &Path,
        link: bool,
        own_files: Option<(seeddesk_core::protected_places::Standing, bool)>,
    ) -> Result<()> {
        let application = self
            .application_registry
            .applications
            .get(application_id)
            .context("the harness names a registered application")?
            .clone();
        let activation_target = LaunchActivationTarget::RegisteredApplication;
        let launch = AcceptedLaunch {
            application_id: application_id.to_owned(),
            application,
            image_declaration: None,
            relay_launcher: false,
            required_executable: None,
            service_context: Default::default(),
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
            parameters: BTreeMap::from([(
                crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                requested.as_os_str().as_bytes().to_vec(),
            )]),
            measurement_key: launch_measurement_key(application_id, &activation_target),
            activation_target,
            activation_source: LaunchActivationSource::Desktop,
            activation: None,
            placement: LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                },
                size: crate::desktop_protocol::LaunchSize::Desktop,
                desktop_initiated: true,
                person_input: true,
            },
            requested: crate::clock::measurement(),
            confirmed_open_path: None,
            kept_open_paths: Vec::new(),
        };
        let (own_files, write) = match own_files {
            Some((standing, write)) => (Some(standing), write),
            None => (None, false),
        };
        self.ask_about_open_path(
            launch,
            application_sandbox::OpenPathQuestion {
                link: link.then(|| seeddesk_core::link_free::RefusedLink {
                    link: requested.to_owned(),
                    target: target.to_owned(),
                }),
                own_files,
                target: target.to_owned(),
                write,
            },
        );
        Ok(())
    }

    /// The person's answer to the question about a launch's opened path
    /// ([`Self::ask_about_open_path`]): on yes, the launch is prepared
    /// again, from the app as it is registered now, opening exactly the place
    /// they were shown; otherwise nothing opens. `person_input` says their own
    /// input led to the answer, which lets the app's window come forward.
    pub(super) fn answer_open_path_link(&mut self, question: u64, open: bool, person_input: bool) {
        let waiting = &mut self.open_path_link_questions.waiting;
        let Some(WaitingLinkLaunch {
            target, mut launch, ..
        }) = waiting
            .iter()
            .position(|waiting| waiting.question == question)
            .and_then(|position| waiting.remove(position))
        else {
            return;
        };
        self.publish_open_path_links();
        if !open {
            self.end_launch_unopened(&launch, "open_path_link_declined");
            return;
        }
        launch.confirmed_open_path = Some(target);
        launch.requested = crate::clock::measurement();
        if person_input {
            launch.activation = Some(WaylandState::desktop_launch_activation(
                &launch.application_id,
                launch.activation_target.clone(),
            ));
        }
        let application_id = launch.application_id.clone();
        let launch_context = launch.launch_context;
        let reference = launch.required_executable.clone();
        if let Err(error) = self.resume_accepted_launch(launch) {
            self.report_application_launch_failure(
                &application_id,
                launch_context,
                reference.as_ref(),
                &error,
            );
        }
    }

    /// Prepares a launch that waited, from the app as it is registered now.
    fn resume_accepted_launch(&mut self, mut launch: AcceptedLaunch) -> Result<()> {
        if let Some(reference) = &launch.required_executable {
            self.executable_leases.require_dispatched(reference)?;
        }
        launch.application = self
            .application_registry
            .applications
            .get(&launch.application_id)
            .context("the application is no longer registered")
            .context(LaunchFailureCause(
                ApplicationLaunchFailureKind::UnknownApplication,
            ))?
            .clone();
        validate_launch_parameters(&launch.application.spec, &launch.parameters)?;
        launch.relay_launcher = crate::desktop_protocol::is_service_relay_launcher(
            &self.wayland.desktop.manifest,
            &launch.application.spec,
        );
        let image_preparation = launch_images::LaunchImagePreparation::snapshot(
            launch.image_declaration.clone(),
            &self.application_registry,
        )?
        .map(|preparation| preparation.with_launch_spec(launch.application.spec.clone()));
        self.prepare_accepted_launch(launch, image_preparation)
    }

    /// Holds `launch` until the X server on `display_number` can say what it
    /// is, or until its readiness deadline starts it without one.
    fn hold_launch_for_x_display(&mut self, launch: PendingLaunch, display_number: u32) {
        let deadline = self.arm_x_display_readiness_deadline(display_number);
        let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number) else {
            unreachable!("the X server was retained immediately before its launch was held")
        };
        info!(
            event = "application_launch_held",
            application_id = %launch.application_id,
            display_number,
            "the application starts once its X server can say what it is"
        );
        instance.launch_deadline = deadline;
        instance.pending_launch = Some(launch);
    }

    /// Starts the app process and records broker launch state; split from
    /// [`Self::spawn_application_with_executable`] so launches deferred on X server readiness
    /// record identical state when triggered later by the event loop.
    fn start_application_process(
        &mut self,
        launch: PendingLaunch,
        x_display: Option<u32>,
    ) -> Result<()> {
        if launch.image_declaration.is_some() && self.registry_image_lifecycle.active {
            if self.registry_image_lifecycle.deferred.len() >= MAX_DEFERRED_IMAGE_LAUNCHES {
                return self.finish_application_process(launch, x_display, Err(
                    anyhow!("declared program startup is busy; try again once registry preparation finishes")
                        .context(LaunchFailureCause(ApplicationLaunchFailureKind::Busy)),
                ));
            }
            let directories = application_image_directories(
                &launch.application,
                launch
                    .image_declaration
                    .as_ref()
                    .and_then(|image| image.registry_directory()),
            );
            let image = launch.image_declaration.clone();
            let mut dispatch = RemoteDispatch(Some(launch));
            self.registry_image_lifecycle
                .deferred
                .push_back(DeferredImageLaunch {
                    directories,
                    image,
                    resume: Box::new(move |runtime| {
                        runtime.start_held_launch(dispatch.0.take().unwrap(), x_display);
                    }),
                });
            return Ok(());
        }
        let preflight = (|| -> Result<ApplicationExecutableIdentities> {
            if let Some(reference) = &launch.required_executable {
                self.executable_leases.require_dispatched(reference)?;
            }
            active_application_executable_identity(&launch.application).context(LaunchFailureCause(
                ApplicationLaunchFailureKind::ProgramUnavailable,
            ))
        })();
        let identity = match preflight {
            Ok(identity) => identity,
            Err(error) => return self.finish_application_process(launch, x_display, Err(error)),
        };
        let activation_token = launch
            .activation
            .clone()
            .map(|source| self.wayland.issue_prepared_activation_token(source));
        let start = ApplicationStart::window(
            launch.relay_launcher.then_some(launch.instance),
            launch.required_executable.clone(),
            activation_token,
        );

        let context = match self.remote_context_for_workspace(&launch.workspace) {
            Ok(context) => context,
            Err(error) => {
                return self.finish_application_process(
                    launch,
                    x_display,
                    Err(error.context(LaunchFailureCause(
                        ApplicationLaunchFailureKind::PreparationFailed,
                    ))),
                )
            }
        };
        let command = context.command(
            &launch.application,
            &launch.workspace,
            x_display,
            &launch.parameters,
            &start,
            launch.sandbox.as_ref(),
        );
        let image_declaration = launch.image_declaration.clone();
        let workspace = launch.workspace.clone();
        let failed_reference = launch.required_executable.clone();
        let failed_application_id = launch.application_id.clone();
        let started_application_id = launch.application_id.clone();
        let external_repository = launch.application.is_from_external_repository();
        let failed_launch_context = launch.launch_context;
        let mut dispatch = RemoteDispatch(Some(launch));
        let registry = application_image_directories(
            &dispatch.0.as_ref().unwrap().application,
            image_declaration
                .as_ref()
                .and_then(|image| image.registry_directory()),
        );
        let launch_instance = dispatch.0.as_ref().unwrap().instance;
        self.launch_worker(
            registry,
            move || {
                if let Some(image) = image_declaration {
                    image.ensure_consistent()?;
                }
                context
                    .start(
                        &started_application_id,
                        external_repository,
                        command?,
                        &workspace,
                        &start,
                    )
                    .map(|started| RemoteStarted(Some(started)))
            },
            move |runtime, result| {
                let launch = dispatch.0.take().unwrap();
                let result = result.and_then(|mut started| {
                    ensure!(
                        runtime.running.load(Ordering::Acquire),
                        "the desktop session ended before program startup"
                    );
                    if let Some(reference) = &launch.required_executable {
                        runtime.executable_leases.require_dispatched(reference)?;
                    }
                    Ok((started.take(), identity))
                });
                if let Err(error) = runtime.finish_application_process(launch, x_display, result) {
                    runtime.report_application_launch_failure(
                        &failed_application_id,
                        failed_launch_context,
                        failed_reference.as_ref(),
                        &error,
                    );
                }
            },
        )
        .inspect_err(|_| {
            self.wayland.window_launch_origins.remove(&launch_instance);
            if let Some(display) = x_display {
                self.stop_xwayland(display);
            }
        })
    }

    fn finish_application_process(
        &mut self,
        launch: PendingLaunch,
        x_display: Option<u32>,
        result: Result<(StartedApplication, ApplicationExecutableIdentities)>,
    ) -> Result<()> {
        let PendingLaunch {
            image_declaration,
            relay_launcher,
            service_relay_image,
            service_context,
            application_id,
            instance: launch_instance,
            launch_context,
            clipboard_without_focus,
            desktop_tools,
            application,
            placement,
            runtime_directory,
            mut workspace,
            listener,
            requested,
            measurement_key,
            activation,
            sandbox,
            parameters,
            ..
        } = launch;
        let person_chosen_path = parameters
            .get(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
            .filter(|_| placement.person_input)
            .cloned();
        let process_started = crate::clock::behaviour();
        let control_origin = activation
            .as_ref()
            .and_then(PreparedActivation::remote_origin);
        let result = result.and_then(|(started, identity)| {
            let mut owned = RemoteStarted(Some(started));
            if let Some(image) = &image_declaration {
                image.ensure_consistent()?;
            }
            ensure!(
                x_display.is_none_or(|display| self.wayland.xwayland.iter().any(
                    |instance| instance.display_number == display && instance.source.is_some()
                )),
                "the application's X server ended before program startup"
            );
            if let Some(listener) = listener {
                workspace.wayland_source = Some(self.insert_prepared_wayland_listener(
                    workspace.wayland_socket.clone(),
                    listener,
                    launch_instance,
                )?);
            }
            Ok((owned.take(), identity))
        });
        match result {
            Ok((
                StartedApplication {
                    admission,
                    child,
                    socket_guard,
                    output,
                },
                ApplicationExecutableIdentities {
                    launcher_image,
                    application_image,
                    launcher: (executable_device, executable_inode),
                },
            )) => {
                let launch_pid = child.id();
                if let Some(serial) = workspace.network_launch {
                    self.application_network.process_started(
                        serial,
                        launch_pid,
                        process_start_ticks(launch_pid).unwrap_or(0),
                    );
                }
                let start_ticks = process_start_ticks(launch_pid).ok();
                let queued = ApplicationPlacement {
                    rectangle: placement.rectangle,
                    application: Some(application_id.clone()),
                    launch_context,
                    launch_pid: Some(launch_pid),
                    arrival: WindowArrival::Launched,
                    desktop_initiated: placement.desktop_initiated && control_origin.is_none(),
                    size: placement.size,
                };
                // The event loop cannot accept the child's Wayland connection
                // until this launch callback returns, so registering its exact
                // process root and placement here cannot race the client.
                if let Some(display_number) = x_display {
                    let Some(xwayland) =
                        current_x_server(&mut self.wayland.xwayland, display_number)
                    else {
                        unreachable!(
                            "the X server was retained immediately before spawning its application"
                        )
                    };
                    xwayland.launch_pid = Some(launch_pid);
                    xwayland.application_instance = Some(launch_instance);
                }
                self.wayland.queue_application(queued);
                self.wayland.begin_launch_timing(
                    &application_id,
                    &measurement_key,
                    launch_pid,
                    requested,
                );
                info!(
                    event = "application_process_started",
                    %application_id,
                    pid = launch_pid,
                    x = placement.rectangle.x,
                    y = placement.rectangle.y,
                    x_display
                );
                self.wake_when_child_ends(&child, &application_id);
                let external_repository = application.is_from_external_repository();
                self.application_children.push(ApplicationChild {
                    person_chosen_path,
                    image_declaration,
                    relay_launcher,
                    service_context,
                    application_id,
                    instance: launch_instance,
                    launch_context,
                    clipboard_without_focus,
                    desktop_tools,
                    registry_directory: application.registry_directory,
                    launcher_registry_directory: application.launcher_registry_directory,
                    cooperation_host_launcher: relay_launcher
                        .then_some(application.cooperation_host_launcher)
                        .flatten(),
                    x_display,
                    runtime_directory,
                    workspace,
                    session_control: Vec::new(),
                    socket_guard,
                    child,
                    build_id: application.build_id,
                    started: process_started,
                    process_start_ticks: start_ticks,
                    launcher_image,
                    application_image,
                    service_relay_image,
                    executable_device,
                    executable_inode,
                    half: ApplicationHalf::Window,
                    sandbox: sandbox.map(application_sandbox::PreparedAppSandbox::into_running),
                    external_repository,
                    output,
                });
                if let Some(admission) = admission {
                    admission.release(self.application_children.last().unwrap())?;
                }
                Ok(())
            }
            Err(error) => {
                self.wayland.window_launch_origins.remove(&launch_instance);
                if let Some(display_number) = x_display {
                    self.stop_xwayland(display_number);
                }
                self.retire_launch_workspace(&workspace);
                remove_application_runtime_directory(&runtime_directory);
                Err(error)
            }
        }
    }

    /// Arms a behaviour-time fallback deadline so a hung X server (neither ready nor dead) won't
    /// strand a launch; failure to arm is non-fatal since healthy servers still signal ready. Fires
    /// via a loop timer in production, or per-turn under the harness's mocked clock.
    fn arm_x_display_readiness_deadline(
        &mut self,
        display_number: u32,
    ) -> Option<XDisplayReadinessDeadline> {
        let deadline = crate::clock::behaviour() + X_DISPLAY_READINESS_TIMEOUT;
        if !crate::clock::behaviour_is_real() {
            return Some(XDisplayReadinessDeadline {
                timer: None,
                deadline,
            });
        }
        match self.loop_handle.insert_source(
            Timer::from_deadline(deadline),
            move |_, _, runtime| {
                runtime.expire_x_display_readiness(display_number);
                TimeoutAction::Drop
            },
        ) {
            Ok(token) => Some(XDisplayReadinessDeadline {
                timer: Some(token),
                deadline,
            }),
            Err(error) => {
                error!(
                    event = "x_display_readiness_deadline_unarmed",
                    display_number,
                    %error,
                    "an X server that never finishes starting would hold its application back"
                );
                None
            }
        }
    }

    fn expire_x_display_readiness(&mut self, display_number: u32) {
        // Clear `launch_deadline` before `take_pending_launch`: when calloop fires this timer, it
        // owns and drops the source on return, so the token must be forgotten before anything tries
        // to remove it mid-dispatch.
        if let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number) {
            instance.launch_deadline = None;
        }
        if let Some(pending) = self.take_pending_launch(display_number) {
            warn!(
                event = "x_display_readiness_timeout",
                application_id = %pending.application_id,
                display_number,
                timeout_seconds = X_DISPLAY_READINESS_TIMEOUT.as_secs(),
                "the X server never finished starting; the application starts without it"
            );
            self.stop_xwayland(display_number);
            self.start_held_launch(pending, None);
        }
    }

    /// Drives X display readiness deadlines without a loop timer on `clock::behaviour()`, needed
    /// under the harness's mocked clock because calloop timers do not follow it.
    pub(super) fn maintain_x_display_readiness(&mut self) {
        let now = crate::clock::behaviour();
        let due =
            self.wayland
                .xwayland
                .iter()
                .filter(|instance| {
                    instance.launch_deadline.as_ref().is_some_and(|deadline| {
                        deadline.timer.is_none() && now >= deadline.deadline
                    })
                })
                .map(|instance| instance.display_number)
                .collect::<Vec<_>>();
        for display_number in due {
            self.expire_x_display_readiness(display_number);
        }
    }

    /// Atomically takes a server's pending launch and its deadline; all start paths (ready, death,
    /// deadline) funnel here so the first wins and subsequent ones see `None`.
    fn take_pending_launch(&mut self, display_number: u32) -> Option<PendingLaunch> {
        let instance = current_x_server(&mut self.wayland.xwayland, display_number)?;
        let deadline = instance.launch_deadline.take();
        let pending = instance.pending_launch.take();
        if let Some(timer) = deadline.and_then(|deadline| deadline.timer) {
            self.loop_handle.remove(timer);
        }
        pending
    }

    /// Starts an X-held launch on its display (or `None` if X failed). Because the launch already
    /// returned to the event loop, spawn failures follow immediate-dispatch policy here: required
    /// executables record operation failure; ordinary launches retire their opening frame and
    /// report failure.
    fn start_held_launch(&mut self, pending: PendingLaunch, x_display: Option<u32>) {
        let _span = performance::span(Phase::ApplicationSpawn);
        let application_id = pending.application_id.clone();
        let launch_context = pending.launch_context;
        let required_executable = pending.required_executable.clone();
        if let Err(error) = self.start_application_process(pending, x_display) {
            self.report_application_launch_failure(
                &application_id,
                launch_context,
                required_executable.as_ref(),
                &error,
            );
        }
    }

    /// Starts an application's X server and returns its display number, binding the listening
    /// socket before spawning the app. The launch waits via [`PendingLaunch`] until the WM finishes
    /// identifying itself, because X clients read that in their first milliseconds.
    #[cfg(test)]
    pub(super) fn start_xwayland(
        &mut self,
        application_id: &str,
        runtime_directory: &Path,
        placement: LaunchPlacement,
        launch_context: u64,
        namespace: &Arc<OwnedFd>,
        _view: &Path,
    ) -> Result<u32> {
        ensure!(
            !crate::spawner::installed(),
            "installed launches must use the asynchronous worker path"
        );
        if let Some(refusal) = &self.xwayland_refusal {
            bail!(
                "application {application_id:?} asked for an X display, and this session has no usable managed X server: {refusal}"
            );
        }
        ensure_x11_socket_directory(&self.application_session)?;
        let machine_x11_directory = self.machine_x11_directory.as_ref().with_context(|| {
            format!(
                "application {application_id:?} asked for an X display on a machine whose X socket directory is unusable"
            )
        })?;
        let session = &self.application_session;
        let (display_number, xwayland, client, process, server_pid) = {
            let display_number = free_x_display_number(
                &self.machine_root,
                machine_x11_directory,
                self.wayland
                    .xwayland
                    .iter()
                    .map(|instance| instance.display_number),
            )?;
            ensure!(
                session.harness.is_some(),
                "local X server requires a headless fixture"
            );
            let mut process = None;
            let mut server_pid = None;
            let (xwayland, client) = XWayland::spawn_with_process(
                &self.wayland.display_handle,
                Some(display_number),
                x_server_environment(
                    &self.application_host,
                    session,
                    runtime_directory,
                    &self.gpu_policy.environment,
                ),
                // The filesystem socket is the one an application resolves DISPLAY
                // through, and it can be given an owner. An abstract socket cannot,
                // so this server would be reachable by anything on the machine.
                false,
                Stdio::null(),
                // An X server that will not start says so on its error stream, and
                // the broker's own is the session journal. Nothing else records
                // why an application never got a display.
                Stdio::inherit(),
                initialize_x11_frame_clocks,
                |command, _| {
                    let mut child = seeddesk_core::descriptor_limit::for_child(command).spawn()?;
                    let pid = child.id();
                    match crate::spawner::ManagedChild::pidfd(&child) {
                        Ok(pidfd) => {
                            process = Some(pidfd);
                            server_pid = Some(pid);
                        }
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(error);
                        }
                    }
                    Ok(smithay::xwayland::XWaylandProcess::new(move || {
                        child.wait()
                    }))
                },
            )
            .with_context(|| format!("start an X server for application {application_id:?}"))?;
            let process = process.context("the X server started no process")?;
            let server_pid = server_pid.context("the X server recorded no PID")?;
            debug_assert_eq!(display_number, xwayland.display_number());
            hand_x11_socket_to_session(display_number, session).with_context(|| {
                format!("expose the X server for application {application_id:?}")
            })?;
            (display_number, xwayland, client, process, server_pid)
        };
        self.retain_prepared_xwayland(
            application_id,
            placement,
            launch_context,
            namespace,
            XLaunch {
                runtime_directory: runtime_directory.to_owned(),
                control_group: None,
                handoff: None,
            },
            display_number,
            xwayland,
            client,
            process,
            server_pid,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn retain_prepared_xwayland(
        &mut self,
        application_id: &str,
        placement: LaunchPlacement,
        launch_context: u64,
        namespace: &Arc<OwnedFd>,
        launch: XLaunch,
        display_number: u32,
        xwayland: XWayland,
        client: Client,
        process: OwnedFd,
        server_pid: u32,
    ) -> Result<u32> {
        // Before the server has drawn anything, because this is the scale
        // every window it maps is measured in: what it is told to be, what its
        // buffer arrives at, and what a pointer position means on it.
        let device_scale = self.x_device_scale();
        apply_x_device_scale(&client, device_scale);
        self.wayland
            .set_client_diagnostic_pid(&client.id(), server_pid);
        let retained = client.clone();
        let source = self
            .loop_handle
            .insert_source(xwayland, move |event, (), runtime| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => runtime.attach_xwayland_window_manager(display_number, x11_socket, &client),
                XWaylandEvent::Error => {
                    error!(
                        event = "xwayland_start_failed",
                        display_number,
                        "the application cannot reach an X display; the session is unaffected"
                    );
                    // X server died while holding this launch, so fall back to starting the
                    // application without a display (`None`), matching immediate X startup failure.
                    let pending = runtime.take_pending_launch(display_number);
                    runtime.stop_xwayland(display_number);
                    if let Some(pending) = pending {
                        runtime.start_held_launch(pending, None);
                    }
                }
            })
            .map_err(|error| anyhow!("insert the X server event source: {error}"))?;
        self.wayland.xwayland.push(XwaylandInstance {
            application_id: application_id.to_owned(),
            launch_pid: None,
            application_instance: None,
            launch_context,
            display_number,
            client: retained,
            device_scale,
            xwm: None,
            answer: None,
            clipboard_stale: false,
            process: Some(process),
            placement: Some(placement),
            override_redirect: Vec::new(),
            stacking: Vec::new(),
            source: Some(source),
            pending_launch: None,
            launch_deadline: None,
            drag_bridge: None,
            drag_bridge_pending: false,
            namespace: Arc::clone(namespace),
            launch,
            explicit_sync_seen: false,
            implicit_sync_reported: false,
        });
        info!(
            event = "xwayland_started",
            application_id,
            display_number,
            device_scale,
            version = MANAGED_X_SERVER_VERSION,
            build = MANAGED_X_SERVER_BUILD,
            explicit_sync_offered = self.wayland.explicit_sync.is_some()
        );
        Ok(display_number)
    }

    /// Attaches the window manager once the X server is ready. Starting it registers a
    /// non-removable event source dispatching through the manager itself, so it is only started
    /// where an instance slot exists to retain it.
    fn attach_xwayland_window_manager(
        &mut self,
        display_number: u32,
        x11_socket: UnixStream,
        client: &Client,
    ) {
        if !self
            .wayland
            .xwayland
            .iter()
            .any(|instance| instance.display_number == display_number)
        {
            warn!(
                event = "xwayland_ready_after_stop",
                display_number, "the application it was started for is already gone"
            );
            return;
        }
        let _step = performance::stall_watch::step(performance::stall_watch::Step::XServerAttach);
        let handle = self.loop_handle.clone();
        // Read before the manager attaches, because everything below holds the
        // instance itself and the name belongs to the generation rather than to
        // any one server.
        let window_manager_name = self
            .wayland
            .desktop
            .manifest
            .policy
            .x_window_manager_name
            .clone();
        let (application_id, process) =
            current_x_server(&mut self.wayland.xwayland, display_number)
                .map(|instance| (instance.application_id.clone(), instance.process.take()))
                .unwrap_or_default();
        // Every call the manager makes that can wait for this server is
        // watched from its first request on, so a server that stops answering
        // is ended rather than holding up the desktop.
        let watched = process
            .ok_or_else(|| io::Error::other("the X server's process is unknown"))
            .and_then(|process| {
                self.x_server_waits()?
                    .watch(display_number, &application_id, &x11_socket, process)
            });
        #[cfg(test)]
        if let (Ok(answer), Some(harness), Some(waits)) = (
            &watched,
            self.application_session.harness.as_deref(),
            self.x_server_waits.as_ref(),
        ) {
            harness.before_x_window_manager(answer, waits.observer());
        }
        // The record of the server's waits is kept whether or not the manager
        // starts: a server the watcher ended while the manager was starting
        // fails that start, and the person is told why all the same.
        let started = match watched {
            Ok(answer) => {
                let waits: Arc<dyn smithay::xwayland::xwm::XwmServerWaits> = answer.clone();
                match X11Wm::start_wm_observed(handle, x11_socket, client.clone(), waits) {
                    Ok(wm) => Ok((wm, answer)),
                    Err(error) => Err((error, Some(answer))),
                }
            }
            Err(error) => Err((Box::<dyn std::error::Error>::from(error), None)),
        };
        match started {
            Ok((wm, answer)) => {
                // Asked before anything else of the server's, once its window
                // manager is the one connection it answers.
                let offers_dri3 = wm.offers_extension("DRI3");
                let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number)
                else {
                    unreachable!("the instance was found immediately above and nothing removes it")
                };
                instance.xwm = Some(wm);
                instance.answer = Some(answer);
                self.wayland.x_drag_bridges_requested = true;
                let runtime_directory = instance.launch.runtime_directory.clone();
                self.judge_x_acceleration(&application_id, display_number, offers_dri3);
                if let Some(name) = window_manager_name {
                    #[cfg(test)]
                    if self.application_session.harness.is_some() {
                        publish_x_window_manager_name(
                            &self.application_session,
                            display_number,
                            &name,
                            &runtime_directory,
                        );
                        self.finish_xwayland_readiness(display_number);
                        return;
                    }

                    let session = self.application_session.clone();
                    if let Err(error) = self.launch_worker(
                        None,
                        move || {
                            publish_x_window_manager_name(
                                &session,
                                display_number,
                                &name,
                                &runtime_directory,
                            );
                        },
                        move |runtime, ()| runtime.finish_xwayland_readiness(display_number),
                    ) {
                        warn!(event = "x_window_manager_name_unpublished", display_number,
                                error = %format_args!("{error:#}"),
                                "X11 programs that decide by window manager name will not recognise this desktop");
                        self.finish_xwayland_readiness(display_number);
                    }
                    return;
                }
                self.finish_xwayland_readiness(display_number);
            }
            Err((error, answer)) => {
                let ended_for = answer.and_then(|answer| answer.ended_for());
                let held_up = ended_for.is_some();
                error!(
                    event = "xwayland_window_manager_failed",
                    display_number,
                    held_up,
                    error = %error,
                    "the application's X windows cannot be managed; the session is unaffected"
                );
                // Xwayland answers no clients until a WM claims the screen, so release any held
                // launch without a display. Calling `stop_xwayland` is also required when the
                // watcher ended the server because no WM exists to report its connection closed.
                let pending = self.take_pending_launch(display_number);
                if pending.is_some() || held_up {
                    self.stop_xwayland(display_number);
                }
                if let Some(pending) = pending {
                    self.start_held_launch(pending, None);
                }
                if let Some(reason) = ended_for {
                    // It never had a window under its manager to be named by.
                    self.tell_x_server_held_up_desktop(&application_id, reason);
                }
            }
        }
    }

    /// Records whether X server `display_number` has GPU acceleration and warns once per session if
    /// the desktop renders on a GPU that Xwayland could not use, preventing silent fallback to slow
    /// software rendering.
    fn judge_x_acceleration(
        &mut self,
        application_id: &str,
        display_number: u32,
        offers_dri3: Result<bool, impl std::fmt::Display>,
    ) {
        let offers_dri3 = match offers_dri3 {
            Ok(offers) => offers,
            Err(error) => {
                // A server that cannot answer this cannot answer its window
                // manager either, which retires it.
                warn!(event = "x_server_acceleration_unknown", application_id, display_number, error = %error);
                return;
            }
        };
        let graphics_card = !self.gpu_policy.render_paths.is_empty();
        let verdict =
            application_x_server_sandbox::XAcceleration::judge(graphics_card, offers_dri3);
        info!(
            event = "x_server_acceleration",
            application_id,
            display_number,
            graphics_card,
            verdict = verdict.label()
        );
        if verdict == application_x_server_sandbox::XAcceleration::Unavailable
            && !std::mem::replace(&mut self.x_acceleration_notice_given, true)
        {
            warn!(
                event = "x_server_acceleration_unavailable",
                application_id,
                display_number,
                "X11 programs draw in software; the X server's own messages above say why"
            );
            self.dispatch_desktop_event(
                application_x_server_sandbox::x_acceleration_unavailable_notice(),
            );
        }
    }

    fn x_server_waits(&mut self) -> io::Result<&super::application_x_server_waits::XServerWaits> {
        if self.x_server_waits.is_none() {
            self.x_server_waits = Some(super::application_x_server_waits::XServerWaits::start()?);
        }
        Ok(self
            .x_server_waits
            .as_ref()
            .expect("the watcher was started immediately above"))
    }

    /// Starts a cumulative wait budget shared across a sequential multi-X-server
    /// pass on the compositor event loop.
    pub(super) fn begin_x_server_pass(
        &self,
    ) -> Option<super::application_x_server_waits::XServerPass> {
        self.x_server_waits
            .as_ref()
            .map(super::application_x_server_waits::XServerWaits::begin_pass)
    }

    fn finish_xwayland_readiness(&mut self, display_number: u32) {
        let _step = performance::stall_watch::step(performance::stall_watch::Step::XServerReady);
        let _pass = self.begin_x_server_pass();
        let Some(instance) = self.wayland.xwayland.iter_mut().find(|instance| {
            instance.display_number == display_number && instance.source.is_some()
        }) else {
            return;
        };
        // Emit `xwayland_ready` (externally observed) only after the bounded WM naming attempt
        // settles, so a waiting client cannot race ahead and read Smithay's provisional name.
        info!(
            event = "xwayland_ready",
            application_id = %instance.application_id,
            display_number
        );
        // XSETTINGS lives on a WM-owned window, so this is the earliest point after connection
        // scale setup to expose the scale to X clients.
        publish_x_settings(instance, &self.wayland.desktop_appearance.x_settings);
        // The resource database is read once, as each client connects,
        // so it has to stand before the held application is let in.
        publish_x_resources(instance, &self.wayland.desktop_appearance.x_resources);
        // Offer the current desktop clipboard only to this server once its WM can own the X
        // selection, so pre-launch copies are pasteable immediately without disturbing other X
        // servers.
        let offer = self.wayland.clipboard_offer.clone();
        offer_clipboard_to_server(instance, offer.as_ref());
        // Work around Smithay stating integer output scales without the connection scale while
        // Xwayland binds outputs during startup; restating leaves one consistent logical size in
        // device pixels with no extra scale stacked on top.
        self.restate_display_scales();
        // The held X11 launch reads the XRandR primary output on startup, so its own server has
        // to state it first. The other servers were told when they started and at every display
        // change since; waiting here for all of them had every program start stall the desktop
        // behind the slowest one.
        let primary = self.primary_output();
        if let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number) {
            publish_x_randr_primary_output(instance, primary.as_ref());
        }
        // Must run last: WM identity, scales, XSETTINGS, Xresources, clipboard, and XRandR are all
        // published so the released X client cannot race ahead of them.
        if let Some(pending) = self.take_pending_launch(display_number) {
            self.start_held_launch(pending, Some(display_number));
        }
    }

    /// Retire only deferred launches whose already-consumed executable
    /// custody ended. Running applications retain their independent owners.
    pub(super) fn retire_invalid_executable_launches(&mut self) {
        let invalid = self
            .wayland
            .xwayland
            .iter()
            .filter_map(|instance| {
                let reference = instance
                    .pending_launch
                    .as_ref()?
                    .required_executable
                    .as_ref()?;
                self.executable_leases
                    .require_dispatched(reference)
                    .err()
                    .map(|_| instance.display_number)
            })
            .collect::<Vec<_>>();
        for display in invalid {
            self.stop_xwayland(display);
        }
    }

    /// Stops one X server and unmaps its windows. Dropping the event source releases the last
    /// process handle (freeing display number, lock file, and socket), while the WM stays until its
    /// connection closes and `disconnected` retires the rest.
    fn stop_xwayland(&mut self, display_number: u32) {
        let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number) else {
            return;
        };
        let application_id = instance.application_id.clone();
        let source = instance.source.take();
        let xwm = instance.xwm.as_ref().map(X11Wm::id);
        // Any launch still waiting here will never start and has no owning process for its runtime
        // dir; taking `pending_launch` and `launch_deadline` prevents the timer from firing after
        // the instance is gone.
        let stranded = instance.pending_launch.take();
        let deadline = instance.launch_deadline.take();
        if let Some(timer) = deadline.and_then(|deadline| deadline.timer) {
            self.loop_handle.remove(timer);
        }
        if let Some(stranded) = stranded {
            warn!(
                event = "application_launch_abandoned",
                application_id = %stranded.application_id,
                display_number,
                "the X server it was waiting for stopped before it could start"
            );
            self.retire_launch_workspace(&stranded.workspace);
            remove_application_runtime_directory(&stranded.runtime_directory);
            self.wayland
                .window_launch_origins
                .remove(&stranded.instance);
            if let Some(reference) = &stranded.required_executable {
                self.failed_required_executable(
                    reference,
                    &anyhow::anyhow!("required launch retired before its process started"),
                );
            }
        }
        if let Some(source) = source {
            self.loop_handle.remove(source);
        }
        if let Some(xwm) = xwm {
            self.wayland.forget_xwayland_windows(xwm);
        } else {
            // Without a WM, no disconnect event will retire this failed server, so remove its entry
            // directly while leaving any older still-retiring server on the same display number
            // intact.
            if let Some(position) = self
                .wayland
                .xwayland
                .iter()
                .rposition(|instance| instance.display_number == display_number)
            {
                self.wayland.xwayland.remove(position);
            }
        }
        #[cfg(test)]
        if let Some(directory) = self
            .machine_x11_directory
            .as_ref()
            .filter(|_| !crate::spawner::installed())
        {
            release_x_display_number(&self.machine_root, directory, display_number);
        }
        info!(event = "xwayland_stopped", application_id, display_number);
    }

    /// Spawns an X drag bridge per running server that lacks one. Deferred out of the client
    /// drag-start request because spawning a process there is unsafe; if bridge startup fails, the
    /// server keeps running without X drop support.
    pub(super) fn ensure_drag_bridges(&mut self) {
        if !std::mem::take(&mut self.wayland.x_drag_bridges_requested) {
            return;
        }

        let displays = self
            .wayland
            .xwayland
            .iter_mut()
            .filter_map(|instance| {
                if instance.xwm.is_none()
                    || instance.source.is_none()
                    || instance.drag_bridge_pending
                {
                    return None;
                }
                if instance.drag_bridge.as_mut().is_some_and(|bridge| {
                    bridge.device_scale != instance.device_scale || !bridge.running()
                }) {
                    instance.drag_bridge = None;
                }
                if instance.drag_bridge.is_some() {
                    return None;
                }
                instance.drag_bridge_pending = true;
                Some((
                    instance.display_number,
                    instance.device_scale,
                    Arc::clone(&instance.namespace),
                    instance.launch.runtime_directory.clone(),
                ))
            })
            .collect::<Vec<_>>();
        for (display_number, scale, namespace, runtime_directory) in displays {
            let session = self.application_session.clone();
            let retained = namespace;
            let result = self.launch_worker(None, move || prepare_x_drag_bridge(&session,
                    display_number, scale, &runtime_directory), move |runtime, result| {
                    let Some(instance) = runtime.wayland.xwayland.iter_mut().find(|instance|
                        instance.display_number == display_number && Arc::ptr_eq(&instance.namespace, &retained)) else { return; };
                    instance.drag_bridge_pending = false;
                    // The bridge works for the same launch as its X server.
                    let account = runtime.wayland.descriptor_accounts.of_client(&instance.client);
                    match result {
                        Ok(bridge) if runtime.running.load(Ordering::Acquire) && instance.source.is_some()
                            && instance.device_scale == scale && instance.drag_bridge.is_none() => {
                            match bridge.adopt(&mut runtime.wayland.display_handle, account) {
                                Ok(bridge) => {
                                    let diagnostic_pid = bridge
                                        .child
                                        .as_ref()
                                        .map(|child| (bridge.client.clone(), child.id()));
                                    instance.drag_bridge = Some(bridge);
                                    if let Some((client, pid)) = diagnostic_pid {
                                        runtime.wayland.set_client_diagnostic_pid(&client, pid);
                                    }
                                    info!(event = "x_drag_bridge_started", display_number, scale);
                                }
                                Err(error) => warn!(event = "x_drag_bridge_unavailable", display_number,
                                    error = %format_args!("{error:#}"), "this application's X windows cannot be dropped on"),
                            }
                        }
                        Ok(_) => {}
                        Err(error) => warn!(event = "x_drag_bridge_unavailable", display_number,
                            error = %format_args!("{error:#}"), "this application's X windows cannot be dropped on"),
                    }
                });
            if let Err(error) = result {
                if let Some(instance) = current_x_server(&mut self.wayland.xwayland, display_number)
                {
                    instance.drag_bridge_pending = false;
                }
                warn!(event = "x_drag_bridge_unavailable", display_number, error = %format_args!("{error:#}"),
                        "this application's X windows cannot be dropped on");
            }
        }
    }

    /// What to call the application whose X server `xwm` the broker ended,
    /// together with why it ended, or nothing when it was not ended by the
    /// broker: the title of one of its windows, as the person last saw it, or
    /// else its application's identity.
    fn x_server_held_up_desktop(
        &self,
        xwm: XwmId,
    ) -> Option<(String, super::application_x_server_waits::Ended)> {
        let instance = self
            .wayland
            .xwayland
            .iter()
            .find(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))?;
        let reason = instance.answer.as_ref()?.ended_for()?;
        let title = self
            .wayland
            .windows
            .iter()
            .filter(|window| window.shell.xwm_id() == Some(xwm))
            .map(|window| window.shell.title())
            .find(|title| !title.is_empty());
        Some((
            title.unwrap_or_else(|| instance.application_id.clone()),
            reason,
        ))
    }

    /// Tells the person that the windows of `name`'s X server were closed and
    /// why. Only its X windows close: its Wayland windows, if it has any, keep
    /// running.
    fn tell_x_server_held_up_desktop(
        &mut self,
        name: &str,
        reason: super::application_x_server_waits::Ended,
    ) {
        let body = match reason {
            super::application_x_server_waits::Ended::HeldUp => format!(
                "Windows of “{name}” stopped responding and were holding up the whole desktop, so SeedDesk closed them. Any other windows of the same program keep running."
            ),
            super::application_x_server_waits::Ended::Flooded => format!(
                "Windows of “{name}” were sending the desktop more than it could keep up with, so SeedDesk closed them to keep the desktop running. Any other windows of the same program keep running."
            ),
        };
        self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Some windows were closed".to_owned(),
            // The name may be a window's whole title, which belongs in the
            // longer body rather than the bounded summary.
            body,
        });
    }

    /// Drops one X server's window manager, once nothing can arrive for it.
    fn retire_xwayland_instance(&mut self, xwm: XwmId) {
        let Some(position) = self
            .wayland
            .xwayland
            .iter()
            .position(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
        else {
            return;
        };
        let mut instance = self.wayland.xwayland.remove(position);
        if let Some(manager) = instance.xwm.as_mut() {
            manager.shutdown_transfers(&self.loop_handle);
        }
        // A server the broker did not stop itself died on its own, and its
        // readiness source is still registered.
        if let Some(source) = instance.source {
            self.loop_handle.remove(source);
            #[cfg(test)]
            if let Some(directory) = self
                .machine_x11_directory
                .as_ref()
                .filter(|_| !crate::spawner::installed())
            {
                release_x_display_number(&self.machine_root, directory, instance.display_number);
            }
            warn!(
                event = "xwayland_exited",
                application_id = %instance.application_id,
                display_number = instance.display_number,
                "the application's X windows are gone; the session and every other client are unaffected"
            );
        }
    }

    /// Detects external login termination (e.g. display manager stop or `loginctl
    /// terminate-session`) and exits the desktop rather than rendering for a dead login.
    fn maintain_login_session(&mut self) {
        let now = crate::clock::behaviour();
        let Some(login) = self.login_session.as_mut() else {
            return;
        };
        if !login.ended(now) {
            return;
        }
        warn!(
            event = "login_session_ended",
            session = %login.id,
            "the login this desktop runs inside ended, so the desktop ends with it"
        );
        self.login_session = None;
        self.running.store(false, Ordering::SeqCst);
    }

    /// Registers a one-shot wakeup for `child` exit so [`Runtime::maintain_application_windows`]
    /// reaps it without timer polling; unwatchable children are reaped on the next unrelated loop
    /// turn.
    fn wake_when_child_ends(
        &self,
        child: &impl crate::spawner::ManagedChild,
        application_id: &str,
    ) {
        let source = crate::spawner::ManagedChild::pidfd(child).and_then(|pidfd| {
            self.loop_handle
                .insert_source(
                    smithay::reexports::calloop::generic::Generic::new(
                        pidfd,
                        smithay::reexports::calloop::Interest::READ,
                        smithay::reexports::calloop::Mode::Level,
                    ),
                    |_, _, _| Ok(smithay::reexports::calloop::PostAction::Remove),
                )
                .map_err(|error| std::io::Error::other(error.error))
        });
        if let Err(error) = source {
            warn!(
                event = "application_exit_unfollowed",
                %application_id,
                %error,
                "the application's end is noticed at the loop's next turn"
            );
        }
    }

    pub(super) fn maintain_application_windows(&mut self) {
        struct EndedApplication {
            application_id: String,
            application_instance: DesktopApplicationInstance,
            launch_context: u64,
            launch_pid: u32,
            status: Option<ExitStatus>,
            outcome: ApplicationExitOutcome,
            process_role: ApplicationProcessRole,
            build_id: Option<String>,
            occurred_unix_ms: u64,
            lifetime_millis: u64,
            start_ticks: Option<u64>,
            executable_device: u64,
            executable_inode: u64,
            /// A sandboxed launch whose holder could not connect its network,
            /// and what the network tool said.
            network_failure: Option<String>,
            output: Option<Arc<LaunchOutput>>,
            external_repository: bool,
        }

        let _span = performance::span(Phase::WindowMaintenance);
        self.maintain_login_session();
        if self.wayland.desktop_error.is_none() {
            match self.wayland.desktop.try_wait() {
                Ok(Some(status)) => {
                    let message = format!("desktop generation exited with {status}");
                    error!(
                        event = "desktop_generation_exited",
                        pid = self.wayland.desktop.pid(),
                        build_id = %self.wayland.desktop.manifest.build_id,
                        path = %self.wayland.desktop.path.display(),
                        %status,
                        "broker resources and clients remain alive; stage a repaired build and press Super+W"
                    );
                    let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
                    self.finalize_desktop_failure(message, shape);
                }
                Ok(None) => {}
                Err(error) => {
                    error!(
                        event = "desktop_generation_wait_failed",
                        pid = self.wayland.desktop.pid(),
                        %error
                    );
                    let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
                    self.finalize_desktop_failure(error.to_string(), shape);
                }
            }
        }
        // Popups a client destroyed without dismissing their children leave
        // dead nodes behind; this is the tracker's own maintenance point.
        self.wayland.popups.cleanup();
        // An application process is not broker infrastructure: however it
        // ends, the session and every other client must keep running.
        let mut ended_x_displays = Vec::new();
        let mut ended_runtimes = Vec::new();
        let mut ended_workspaces = Vec::new();
        let mut ended_applications = Vec::new();
        self.application_children.retain_mut(|application_child| {
            let mut ended_status = None;
            let mut ended_outcome = None;
            let still_running = match application_child.child.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => {
                    ended_status = Some(status);
                    ended_outcome = Some(application_exit_outcome(Some(status)));
                    let launch_serial = match application_child.instance {
                        DesktopApplicationInstance::Launch { serial } => Some(serial),
                        _ => None,
                    };
                    if status.success() {
                        info!(
                            event = "application_process_exited",
                            application_id = %application_child.application_id,
                            pid = application_child.child.id(),
                            start_ticks = application_child.process_start_ticks,
                            launch_serial,
                            exit_code = status.code(),
                            %status
                        );
                    } else {
                        error!(
                            event = "application_process_failed",
                            application_id = %application_child.application_id,
                            pid = application_child.child.id(),
                            start_ticks = application_child.process_start_ticks,
                            launch_serial,
                            exit_code = status.code(),
                            %status,
                            "the session and its surviving clients remain alive"
                        );
                    }
                    false
                }
                Err(error) => {
                    ended_outcome = Some(ApplicationExitOutcome::WaitFailed {});
                    let launch_serial = match application_child.instance {
                        DesktopApplicationInstance::Launch { serial } => Some(serial),
                        _ => None,
                    };
                    error!(
                        event = "application_process_wait_failed",
                        application_id = %application_child.application_id,
                        pid = application_child.child.id(),
                        start_ticks = application_child.process_start_ticks,
                        launch_serial,
                        %error,
                        "the session and its surviving clients remain alive"
                    );
                    false
                }
            };
            // Each X server and runtime dir belongs to one application; once it exits, reclaim the
            // display number, lock file, and per-launch service sockets.
            if !still_running {
                // Child handle tracks only the launch leader; a reparented daemon still inherits
                // the socket filter, so the kernel listener must outlive the leader until the
                // entire lineage exits.
                application_child.socket_guard.outlive_launch_leader();
                let process_role = match application_child.half {
                    ApplicationHalf::Window => ApplicationProcessRole::Window,
                    ApplicationHalf::Background => ApplicationProcessRole::Background,
                };
                ended_applications.push(EndedApplication {
                    application_id: application_child.application_id.clone(),
                    application_instance: application_child.instance,
                    launch_context: application_child.launch_context,
                    launch_pid: application_child.child.id(),
                    status: ended_status,
                    outcome: ended_outcome.unwrap_or(ApplicationExitOutcome::WaitFailed {}),
                    process_role,
                    build_id: application_child.build_id.clone(),
                    occurred_unix_ms: crate::clock::wall_unix_millis(),
                    lifetime_millis: crate::clock::behaviour_since(application_child.started)
                        .as_millis()
                        .try_into()
                        .unwrap_or(u64::MAX),
                    start_ticks: application_child.process_start_ticks,
                    executable_device: application_child.executable_device,
                    executable_inode: application_child.executable_inode,
                    output: application_child.output.clone(),
                    external_repository: application_child.external_repository,
                    network_failure: application_child
                        .sandbox
                        .as_ref()
                        .and_then(|_| {
                            seeddesk_core::app_sandbox_launch::private_directory(
                                &application_child.runtime_directory,
                            )
                        })
                        .and_then(|private| {
                            seeddesk_core::app_sandbox_launch::network_failure(&private)
                        }),
                });
                ended_x_displays.extend(application_child.x_display);
                ended_runtimes.push(application_child.runtime_directory.clone());
                ended_workspaces.push(application_child.workspace.clone());
            }
            still_running
        });
        // A half the broker ended because its repository is no longer
        // listed did not crash, and is reported as no incident.
        let mut stopped_on_purpose = Vec::new();
        for ended in &ended_applications {
            if ended.process_role == ApplicationProcessRole::Background
                && self.background_half_ended(&ended.application_id, ended.status)
            {
                stopped_on_purpose.push(ended.application_instance);
            }
        }
        if !ended_applications.is_empty() {
            self.service_principal_relays.prune();
        }
        for ended in ended_applications {
            self.wayland
                .application_process_roles
                .remove(&ended.application_instance);
            self.close_desktop_service_requests_for_instance(ended.application_instance);
            self.stop_service_captures_for_instance(ended.application_instance);
            self.wayland
                .desktop_tool_launch_ended(ended.application_instance);
            // A sandboxed app whose internet connection could not be set up
            // never ran: the person is told why, and nothing is investigated.
            if let Some(detail) = &ended.network_failure {
                warn!(
                    event = "application_network_unavailable",
                    application_id = %ended.application_id,
                    reason = %detail
                );
                self.dispatch_desktop_event(DesktopEvent::ApplicationLaunchFailed {
                    application_id: ended.application_id.clone(),
                    launch_context: ended.launch_context,
                    reason: ApplicationLaunchFailureKind::NetworkUnavailable,
                    detail: Some(detail.clone()),
                });
            }
            let incident_id = if records_crash_incident(
                &ended.outcome,
                ended.network_failure.is_some(),
                stopped_on_purpose.contains(&ended.application_instance),
                ended.external_repository,
            ) {
                ended.build_id.as_ref().and_then(|build_id| {
                    let recorder = self.application_crash_recorder.as_ref()?;
                    let incident_id = Uuid::new_v4().simple().to_string();
                    let report = ApplicationCrashReport {
                        schema: APPLICATION_CRASH_SCHEMA,
                        incident_id: incident_id.clone(),
                        application_id: ended.application_id.clone(),
                        build_id: build_id.clone(),
                        process_role: ended.process_role,
                        outcome: ended.outcome,
                        occurred_unix_ms: ended.occurred_unix_ms,
                        lifetime_millis: ended.lifetime_millis,
                        run_id: self.run_id.clone(),
                        broker_build_id: crate::build_id().to_owned(),
                        pid: ended.launch_pid,
                        start_ticks: ended.start_ticks,
                        executable_device: ended.executable_device,
                        executable_inode: ended.executable_inode,
                    };
                    match recorder.record(ApplicationCrash {
                        report,
                        output: ended.output.clone(),
                    }) {
                        Ok(()) => {
                            info!(
                                event = "application_crash_capsule_started",
                                incident = %incident_id,
                                application_id = %ended.application_id
                            );
                            Some(incident_id)
                        }
                        Err(error) => {
                            error!(
                                event = "application_crash_capsule_failed",
                                application_id = %ended.application_id,
                                error = %format_args!("{error:#}")
                            );
                            None
                        }
                    }
                })
            } else {
                None
            };
            self.dispatch_desktop_event(DesktopEvent::ApplicationExited {
                application_id: ended.application_id.clone(),
                application_instance: ended.application_instance,
                launch_context: ended.launch_context,
                outcome: ended.outcome,
                process_role: ended.process_role,
                build_id: ended.build_id,
                incident_id,
                occurred_unix_ms: ended.occurred_unix_ms,
                lifetime_millis: ended.lifetime_millis,
            });
            // Discard unconsumed launch placement if the process exits before mapping a window;
            // otherwise the queue leaks and PID reuse could misplace a future instance.
            self.wayland
                .discard_queued_application(Some(&ended.application_id), Some(ended.launch_pid));
            // Record an ending without content separately, then retire the
            // timer so no later launch can inherit this one's whole lifetime.
            self.wayland.forget_launch_timing(ended.launch_pid);
            self.application_idle_inhibitor_connections
                .retain(|_, connection| connection.launch_pid != ended.launch_pid);
        }
        for display_number in ended_x_displays {
            self.stop_xwayland(display_number);
        }
        // Before the runtime directory each stood in is taken away, because
        // withdrawing the listener is what stops this session accepting on a
        // socket that is about to be unlinked.
        for workspace in &ended_workspaces {
            self.retire_launch_workspace(workspace);
        }
        for runtime_directory in &ended_runtimes {
            remove_application_runtime_directory(runtime_directory);
        }
        let session_control_changed =
            !ended_runtimes.is_empty() && self.rebuild_application_session_control();
        if !ended_runtimes.is_empty() {
            self.refresh_application_idle_inhibitors(true);
        }
        self.cleanup_retired_application_directories();
        if session_control_changed && self.desktop_restored {
            self.dispatch_desktop_event(DesktopEvent::ApplicationSessionControlChanged);
        }
    }

    /// Draws pending client damage. Kept separate from window maintenance so `frame_render` costs
    /// are not misattributed to the reaping and reconciling phase.
    pub(super) fn draw_client_damage(&mut self) {
        match self.wayland.take_redraw_request() {
            RedrawRequest::Nothing => {}
            RedrawRequest::Everything => self.redraw_all(),
            RedrawRequest::Regions(regions) => self.redraw_outputs(|output| {
                regions
                    .iter()
                    .any(|damage| rectangles_intersect(*damage, output))
            }),
        }
    }

    pub(super) fn registry_images_ready_for_change(&self) -> bool {
        !self.registry_image_lifecycle.active && self.pending_launch_completions.is_empty()
    }

    /// All candidate guards/snapshots must drop inside this closure, on either
    /// result, before reconciliation can observe the final link bookkeeping.
    pub(super) fn with_registry_image_transaction<T>(
        &mut self,
        transaction: impl FnOnce(&mut Self) -> T,
    ) -> Result<T> {
        ensure!(
            self.registry_images_ready_for_change(),
            "a program is still being prepared"
        );
        // Claim before any hardlink mutation. Busy startup capacity must refuse
        // the transaction while the old image stamps still hold.
        if !self.retained_launch_images().is_empty() {
            self.registry_image_lifecycle.reserved_worker = Some(BrokerLaunchSlot::claim()?);
        }
        self.registry_image_lifecycle.active = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| transaction(self)));
        self.reconcile_registry_images();
        match result {
            Ok(result) => Ok(result),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    fn retained_launch_images(&self) -> Vec<Arc<launch_images::RetainedLaunchImage>> {
        let mut images = self
            .application_children
            .iter()
            .filter_map(|child| child.image_declaration.clone())
            .chain(
                self.wayland
                    .xwayland
                    .iter()
                    .filter_map(|server| server.pending_launch.as_ref())
                    .filter_map(|launch| launch.image_declaration.clone()),
            )
            .chain(
                self.registry_image_lifecycle
                    .deferred
                    .iter()
                    .filter_map(|launch| launch.image.clone()),
            )
            .collect::<Vec<_>>();
        #[cfg(test)]
        if let Some(stub) = &self.launch_stub {
            images.extend(
                stub.launches
                    .iter()
                    .filter_map(|launch| launch.started())
                    .filter(|launch| stub.registry_directories.contains_key(&launch.serial))
                    .filter_map(|launch| launch.image_declaration.clone()),
            );
        }
        images.sort_unstable_by_key(|image| Arc::as_ptr(image) as usize);
        images.dedup_by(|a, b| Arc::ptr_eq(a, b));
        images
    }

    fn registry_directories_in_custody(&self) -> BTreeSet<PathBuf> {
        let mut leased = application_registry_directories_in_custody(
            self.application_children.iter().flat_map(|child| {
                [
                    &child.registry_directory,
                    &child.launcher_registry_directory,
                ]
            }),
            self.wayland
                .xwayland
                .iter()
                .filter_map(|server| server.pending_launch.as_ref()),
        );
        leased.extend(
            self.retained_launch_images()
                .iter()
                .filter_map(|image| image.registry_directory().cloned()),
        );
        leased.extend(
            self.registry_image_lifecycle
                .deferred
                .iter()
                .flat_map(|launch| launch.directories.iter().cloned()),
        );
        leased.extend(
            self.pending_launch_registry_directories
                .iter()
                .map(|(_, path)| path.clone()),
        );
        if let Some(host) = &self.cooperation_host {
            leased.extend(host.registry_directories());
        }
        #[cfg(test)]
        if let Some(stub) = &self.launch_stub {
            leased.extend(stub.registry_directories.values().flatten().cloned());
        }
        leased
    }

    /// One bounded worker owns retirement and then rechecks the same open
    /// images. No path is reopened, no running process or window is replaced.
    fn reconcile_registry_images(&mut self) {
        let leased = self.registry_directories_in_custody();
        let current = self.application_registry.directory.clone();
        let (retained, mut retired): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.retired_application_directories)
                .into_iter()
                .partition(|path| path == &current || leased.contains(path));
        self.retired_application_directories = retained;
        let images = self.retained_launch_images();
        if images.is_empty() {
            cleanup_retired_application_directories(&mut retired, &current, &BTreeSet::new());
            self.retired_application_directories.extend(retired);
            self.finish_registry_image_reconciliation();
            return;
        }
        if retired.is_empty() && images.iter().all(|image| image.ensure_consistent().is_ok()) {
            self.finish_registry_image_reconciliation();
            return;
        }
        self.registry_image_lifecycle.active = true;
        // Preserve paths if worker admission fails; its closure otherwise owns
        // them until cleanup has finished, independently from the loop lifetime.
        let retry_retired = retired.clone();
        let slot = self
            .registry_image_lifecycle
            .reserved_worker
            .take()
            .map(Ok)
            .unwrap_or_else(BrokerLaunchSlot::claim);
        let result = slot.and_then(|slot| {
            self.launch_worker_in_slot(
                slot,
                images
                    .iter()
                    .filter_map(|image| image.registry_directory().cloned())
                    .collect::<Vec<_>>(),
                move || {
                    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        cleanup_retired_application_directories(
                            &mut retired,
                            &current,
                            &BTreeSet::new(),
                        );
                        let mut errors = Vec::new();
                        for image in images {
                            if let Err(error) = image.reconcile_registered_metadata_on_worker() {
                                errors.push(format!("{error:#}"));
                            }
                        }
                        errors
                    }));
                    let errors = checked.unwrap_or_else(|_| {
                        vec![
                            "registry image recheck panicked; unchanged stamps were not published"
                                .to_owned(),
                        ]
                    });
                    (retired, errors)
                },
                |runtime, (retired, errors)| {
                    runtime.retired_application_directories.extend(retired);
                    for error in errors {
                        warn!(event = "retained_launch_image_reconciliation_failed", %error);
                    }
                    runtime.finish_registry_image_reconciliation();
                },
            )
        });
        if let Err(error) = result {
            self.retired_application_directories.extend(retry_retired);
            warn!(event = "retained_launch_image_worker_start_failed", %error);
            // Facts stay fail-closed and held starts retain their strict check.
            self.finish_registry_image_reconciliation();
        }
    }

    fn finish_registry_image_reconciliation(&mut self) {
        self.registry_image_lifecycle.reserved_worker = None;
        self.registry_image_lifecycle.active = false;
        let deferred = std::mem::take(&mut self.registry_image_lifecycle.deferred);
        for launch in deferred {
            (launch.resume)(self);
        }
    }

    /// Swaps in a prepared registry and returns the previous one for retirement. Invalidates the
    /// last bundled-application replacement record at the swap point so no future commit path can
    /// inherit stale confirmation across generations.
    #[must_use]
    pub(super) fn install_application_registry(
        &mut self,
        candidate: ApplicationRegistry,
    ) -> ApplicationRegistry {
        self.active_bundled_replacement = None;
        std::mem::replace(&mut self.application_registry, candidate)
    }

    pub(super) fn retire_application_registry(&mut self, registry: ApplicationRegistry) {
        self.retired_application_directories
            .push(registry.directory);
        self.cleanup_retired_application_directories();
    }

    fn cleanup_retired_application_directories(&mut self) {
        // A pending strict snapshot/hash or exec check must finish before an
        // unlink changes its exact-file stamp. Completion retries this work.
        if !self.retired_application_directories.is_empty()
            && self.registry_images_ready_for_change()
        {
            let leased = self.registry_directories_in_custody();
            if self
                .retired_application_directories
                .iter()
                .any(|path| path != &self.application_registry.directory && !leased.contains(path))
            {
                self.reconcile_registry_images();
            }
        }
    }
}

/// A held X launch owns its exact target executable before any process exists.
/// Transfer to ApplicationChild, or cancellation, is the only end of that
/// custody; a generation replacement cannot collect its registry directory.
fn application_registry_directories_in_custody<'a>(
    running: impl Iterator<Item = &'a Option<PathBuf>>,
    pending: impl Iterator<Item = &'a PendingLaunch>,
) -> BTreeSet<PathBuf> {
    running
        .filter_map(Clone::clone)
        .chain(pending.flat_map(|launch| {
            application_image_directories(
                &launch.application,
                launch
                    .image_declaration
                    .as_ref()
                    .and_then(|image| image.registry_directory()),
            )
        }))
        .collect()
}

fn application_image_directories(
    application: &ActiveApplication,
    image: Option<&PathBuf>,
) -> Vec<PathBuf> {
    let mut directories = application.registry_directories();
    if let Some(image) = image {
        if !directories.contains(image) {
            directories.push(image.clone());
        }
    }
    directories
}

/// What a headless session needs to hold a launch on an X server, which it
/// never starts: a headless session refuses X displays.
#[cfg(test)]
impl Runtime {
    /// Holds a launch on a silent X server that never becomes ready or exits (only its readiness
    /// deadline cancels it). Uses a non-existent program so fallback startup fails pre-spawn
    /// without ending the headless test; caller must hold the returned `UnixStream` to keep the
    /// server alive.
    pub(in crate::compositor) fn hold_a_launch_on_a_silent_x_server(
        &mut self,
        directory: &Path,
    ) -> Result<(u32, std::os::unix::net::UnixStream)> {
        let display_number =
            1000 + u32::try_from(self.wayland.xwayland.len()).context("count the X servers")?;
        self.hold_a_launch_on_a_silent_x_server_at(directory, display_number)
    }

    /// Simulates stopping a WM-attached X server: abandons its launch and drops its readiness
    /// source while keeping its entry until [`Self::retire_stopped_silent_x_server`] simulates WM
    /// disconnect.
    pub(in crate::compositor) fn stop_silent_x_server_keeping_its_entry(&mut self, display: u32) {
        let instance = current_x_server(&mut self.wayland.xwayland, display).unwrap();
        instance.source = None;
        let stranded = instance.pending_launch.take().unwrap();
        let deadline = instance.launch_deadline.take();
        if let Some(timer) = deadline.and_then(|deadline| deadline.timer) {
            self.loop_handle.remove(timer);
        }
        self.retire_launch_workspace(&stranded.workspace);
        remove_application_runtime_directory(&stranded.runtime_directory);
        self.wayland
            .window_launch_origins
            .remove(&stranded.instance);
    }

    /// Drops the oldest entry for `display`, as a stopped server's window
    /// manager reporting the connection closed does.
    pub(in crate::compositor) fn retire_stopped_silent_x_server(&mut self, display: u32) {
        let position = self
            .wayland
            .xwayland
            .iter()
            .position(|server| server.display_number == display)
            .unwrap();
        self.wayland.xwayland.remove(position);
    }

    pub(in crate::compositor) fn hold_a_launch_on_a_silent_x_server_at(
        &mut self,
        directory: &Path,
        display_number: u32,
    ) -> Result<(u32, std::os::unix::net::UnixStream)> {
        let service_relay_image = self.accepted_service_relay_image()?;
        let (server, broker) = std::os::unix::net::UnixStream::pair()?;
        let client = self
            .wayland
            .display_handle
            .insert_client(broker, Arc::new(ClientState::default()))
            .context("connect the silent X server")?;
        let runtime_directory = directory.join(format!("x-launch-{display_number}"));
        fs::create_dir_all(&runtime_directory)?;
        let namespace: Arc<OwnedFd> = Arc::new(File::open("/proc/thread-self/ns/mnt")?.into());
        let placement = LaunchPlacement {
            rectangle: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            size: LaunchSize::Program,
            desktop_initiated: true,
            person_input: false,
        };
        let device_scale = self.x_device_scale();
        self.wayland.xwayland.push(XwaylandInstance {
            application_id: "silent-x-program".to_owned(),
            launch_pid: None,
            application_instance: None,
            launch_context: 0,
            display_number,
            client,
            device_scale,
            xwm: None,
            answer: None,
            clipboard_stale: false,
            process: None,
            placement: Some(placement),
            override_redirect: Vec::new(),
            stacking: Vec::new(),
            source: None,
            pending_launch: None,
            launch_deadline: None,
            drag_bridge: None,
            drag_bridge_pending: false,
            namespace: Arc::clone(&namespace),
            launch: XLaunch {
                runtime_directory: runtime_directory.clone(),
                control_group: None,
                handoff: None,
            },
            explicit_sync_seen: false,
            implicit_sync_reported: false,
        });
        let launch = PendingLaunch {
            image_declaration: None,
            relay_launcher: false,
            service_relay_image,
            required_executable: None,
            listener: None,
            service_context: BTreeMap::new(),
            application_id: "silent-x-program".to_owned(),
            instance: DesktopApplicationInstance::Launch {
                serial: u64::from(display_number),
            },
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
            application: ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec: ApplicationSpec {
                    launcher: None,
                    id: "silent-x-program".to_owned(),
                    source: ApplicationSource::Bundled {
                        artifact: "program".to_owned(),
                    },
                    arguments: Vec::new(),
                    working_directory: ApplicationWorkingDirectory::ProjectRoot,
                    environment: BTreeMap::new(),
                    display_server: ApplicationDisplayServer::XWayland,
                    background: None,
                },
                executable: runtime_directory.join("program"),
                registry_directory: None,
                build_id: None,
                app_sandbox: None,
            },
            parameters: BTreeMap::new(),
            activation: None,
            placement,
            runtime_directory: runtime_directory.clone(),
            workspace: LaunchWorkspace {
                runtime_directory: runtime_directory.clone(),
                namespace,

                wayland_socket: runtime_directory.join("wayland"),
                wayland_source: None,
                control_group: None,
                network_launch: None,
            },
            requested: crate::clock::measurement(),
            measurement_key: "silent-x-program".into(),
            sandbox: None,
        };
        self.hold_launch_for_x_display(launch, display_number);
        Ok((display_number, server))
    }

    pub(in crate::compositor) fn declare_silent_x_launch_image(
        &mut self,
        display: u32,
        image: Arc<launch_images::RetainedLaunchImage>,
    ) {
        current_x_server(&mut self.wayland.xwayland, display)
            .unwrap()
            .pending_launch
            .as_mut()
            .unwrap()
            .image_declaration = Some(image);
    }

    /// Complete the fixture's readiness on this exact turn, without a real
    /// server or a clock race. The ordinary held-start boundary still runs.
    pub(in crate::compositor) fn release_silent_x_launch(&mut self, display: u32) {
        let pending = current_x_server(&mut self.wayland.xwayland, display)
            .unwrap()
            .pending_launch
            .take()
            .unwrap();
        self.start_held_launch(pending, None);
    }

    pub(in crate::compositor) fn x_server_holds_a_launch(&self, display_number: u32) -> bool {
        self.wayland.xwayland.iter().any(|instance| {
            instance.display_number == display_number && instance.pending_launch.is_some()
        })
    }
}

#[cfg(test)]
#[path = "crash_recorder_tests.rs"]
mod crash_recorder_tests;

#[cfg(test)]
#[path = "pending_launch_tests.rs"]
mod pending_launch_tests;

#[cfg(test)]
mod executable_identity_tests {
    use super::*;
    use crate::desktop_protocol::ApplicationLauncher;
    use std::os::unix::fs::FileExt;

    fn direct(id: &str, source: ApplicationSource, executable: PathBuf) -> ActiveApplication {
        ActiveApplication {
            spec: ApplicationSpec {
                id: id.to_owned(),
                source,
                launcher: None,
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
            executable,
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            registry_directory: None,
            build_id: None,
            app_sandbox: None,
        }
    }

    fn wrapped(executable: PathBuf) -> ActiveApplication {
        let mut application = direct(
            "wrapped",
            ApplicationSource::System {
                executable: executable.to_str().unwrap().to_owned(),
            },
            executable,
        );
        application.spec.launcher = Some(ApplicationLauncher {
            source: ApplicationSource::Bundled {
                artifact: "holder".to_owned(),
            },
            arguments: vec!["--literal prefix; $HOME".to_owned()],
        });
        application
    }

    fn command(application: &ActiveApplication, half: ApplicationHalf) -> Result<Command> {
        registered_application_command(
            application,
            &test_session(),
            &LaunchSurroundings {
                background_work_available: false,
                gpu_environment: &[],
                runtime_directory: Path::new("/run/fixture-launch"),
                wayland_display: Path::new("wayland"),
                session_control_notify: Path::new("/run/fixture-notify"),
                idle_inhibitor_socket: Path::new("/run/fixture-inhibit"),
                application_network_accounting: Path::new("/run/fixture-network"),
                process_io_accounting: Path::new("/run/fixture-io"),
                x_display: None,
                x_input_method: false,
                input_method_environment: &[],
                activation_token: None,
            },
            Path::new("/fixture-project"),
            &BTreeMap::new(),
            half,
        )
    }

    #[test]
    fn typed_launcher_uses_literal_prefix_exact_target_and_both_halves_arguments() {
        seeddesk_test_seal::seal_test!();
        let mut application = wrapped(PathBuf::from("/retained/target image"));
        application.launcher_executable = Some(PathBuf::from("/retained/holder image"));
        application.spec.arguments = vec![ApplicationValue::Literal {
            text: "--window; $HOME".to_owned(),
        }];
        application.spec.background = Some(vec![ApplicationValue::Literal {
            text: "--background".to_owned(),
        }]);
        for (half, last) in [
            (ApplicationHalf::Window, "--window; $HOME"),
            (ApplicationHalf::Background, "--background"),
        ] {
            let command = command(&application, half).unwrap();
            assert_eq!(command.get_program(), OsStr::new("/retained/holder image"));
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                [
                    OsStr::new("--literal prefix; $HOME"),
                    OsStr::new("/retained/target image"),
                    OsStr::new(last),
                ]
            );
        }
        application.launcher_executable = None;
        assert!(command(&application, ApplicationHalf::Window).is_err());
        application.spec.launcher = None;
        let direct = command(&application, ApplicationHalf::Window).unwrap();
        assert_eq!(direct.get_program(), application.executable.as_os_str());
        assert_eq!(
            direct.get_args().collect::<Vec<_>>(),
            [OsStr::new("--window; $HOME")]
        );
        application.launcher_executable = Some(PathBuf::from("/unaccepted/holder"));
        assert!(command(&application, ApplicationHalf::Window).is_err());
    }

    #[test]
    fn launcher_binding_requires_a_primary_image_and_rebinds_each_candidate() {
        seeddesk_test_seal::seal_test!();
        let mut primary = direct(
            "primary",
            ApplicationSource::Bundled {
                artifact: "holder".to_owned(),
            },
            PathBuf::from("/candidate-one/holder"),
        );
        primary.registry_directory = Some(PathBuf::from("/candidate-one"));
        let mut applications = BTreeMap::from([
            ("primary".to_owned(), primary),
            (
                "wrapped".to_owned(),
                wrapped(PathBuf::from("/system/target")),
            ),
        ]);
        bind_application_launchers(&mut applications).unwrap();
        let previous = applications["wrapped"].clone();
        assert_eq!(
            previous.launcher_executable.as_deref(),
            Some(Path::new("/candidate-one/holder"))
        );
        assert_eq!(
            previous.launcher_registry_directory.as_deref(),
            Some(Path::new("/candidate-one"))
        );
        assert_eq!(previous.registry_directory, None);
        applications.get_mut("primary").unwrap().executable =
            PathBuf::from("/candidate-two/holder");
        applications.get_mut("primary").unwrap().registry_directory =
            Some(PathBuf::from("/candidate-two"));
        bind_application_launchers(&mut applications).unwrap();
        assert_eq!(
            applications["wrapped"].launcher_executable.as_deref(),
            Some(Path::new("/candidate-two/holder"))
        );
        assert_eq!(
            applications["wrapped"]
                .launcher_registry_directory
                .as_deref(),
            Some(Path::new("/candidate-two"))
        );
        assert_eq!(
            previous.launcher_executable.as_deref(),
            Some(Path::new("/candidate-one/holder"))
        );
        applications.remove("primary");
        assert!(bind_application_launchers(&mut applications).is_err());
    }

    fn pending(application: ActiveApplication, runtime: &Path) -> PendingLaunch {
        PendingLaunch {
            image_declaration: None,
            relay_launcher: true,
            service_relay_image: Arc::new(File::open("/proc/self/exe").unwrap()),
            required_executable: None,
            listener: None,
            service_context: BTreeMap::new(),
            application_id: application.spec.id.clone(),
            instance: DesktopApplicationInstance::Launch { serial: 1 },
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
            application,
            parameters: BTreeMap::new(),
            activation: None,
            placement: LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                },
                size: LaunchSize::Program,
                desktop_initiated: true,
                person_input: false,
            },
            runtime_directory: runtime.to_path_buf(),
            workspace: LaunchWorkspace::headless(runtime.to_path_buf()).unwrap(),
            requested: crate::clock::measurement(),
            measurement_key: "custody-fixture".to_owned(),
            sandbox: None,
        }
    }

    #[test]
    fn reaped_generation_is_refused_before_its_numeric_pid_can_be_pinned() {
        use std::os::unix::process::ExitStatusExt;

        seeddesk_test_seal::seal_test!();
        for status in [ExitStatus::from_raw(0), ExitStatus::from_raw(256)] {
            let resolved = std::cell::Cell::new(false);
            let result = pin_service_relay_image(Some(status), || {
                resolved.set(true);
                // A reused numeric PID could name a live, readable process.
                Some(std::process::id())
            });
            assert!(result.is_err());
            assert!(!resolved.get());
        }
        let image = pin_service_relay_image(None, || Some(std::process::id())).unwrap();
        let current = File::open("/proc/self/exe").unwrap();
        assert_eq!(
            executable_identity(&image).unwrap(),
            executable_identity(&current).unwrap()
        );
    }

    #[test]
    fn pending_launch_keeps_accepted_helper_image_after_generation_replacement() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let generation = root.path().join("generation");
        fs::create_dir(&generation).unwrap();
        let helper = generation.join("desktop");
        seeddesk_atomic_file::write(&helper, b"accepted helper").unwrap();
        let image = Arc::new(File::open(&helper).unwrap());
        let accepted = executable_identity(&image).unwrap();
        let payload = root.path().join("payload");
        seeddesk_atomic_file::write(&payload, b"application payload").unwrap();
        let application = direct(
            "payload",
            ApplicationSource::System {
                executable: payload.to_str().unwrap().to_owned(),
            },
            payload,
        );
        let mut launch = pending(application, root.path());
        launch.service_relay_image = image;
        let identities = active_application_executable_identity(&launch.application).unwrap();
        assert_ne!(accepted, identities.launcher);

        let retired = root.path().join("retired-generation");
        fs::rename(&generation, &retired).unwrap();
        fs::create_dir(&generation).unwrap();
        seeddesk_atomic_file::write(&helper, b"replacement helper").unwrap();
        let current = File::open(&helper).unwrap();
        assert_ne!(accepted, executable_identity(&current).unwrap());
        fs::remove_file(retired.join("desktop")).unwrap();
        fs::remove_dir(&retired).unwrap();

        // Preparation and an X readiness wait own this launch, independently
        // of whichever generation becomes current before process completion.
        let PendingLaunch {
            service_relay_image,
            ..
        } = launch;
        assert_eq!(accepted, executable_identity(&service_relay_image).unwrap());
        assert_eq!(service_relay_image.metadata().unwrap().nlink(), 0);
        let mut contents = [0; 15];
        service_relay_image.read_exact_at(&mut contents, 0).unwrap();
        assert_eq!(&contents, b"accepted helper");
    }

    #[test]
    fn external_payload_and_old_primary_survive_each_launch_custodian() {
        seeddesk_test_seal::seal_test!();
        let root = tempfile::tempdir().unwrap();
        let payload = root.path().join("payload-registry");
        let launcher = root.path().join("launcher-registry");
        let unused = root.path().join("unused-registry");
        let current = root.path().join("current-registry");
        for directory in [&payload, &launcher, &unused, &current] {
            fs::create_dir(directory).unwrap();
        }
        let target = payload.join("program");
        let holder = launcher.join("holder");
        seeddesk_atomic_file::write(&target, b"payload").unwrap();
        seeddesk_atomic_file::write(&holder, b"old holder").unwrap();
        let mut primary = direct(
            "primary",
            ApplicationSource::Bundled {
                artifact: "holder".to_owned(),
            },
            holder.clone(),
        );
        primary.registry_directory = Some(launcher.clone());
        primary.build_id = Some("old-primary-build".to_owned());
        let original_primary = primary.spec.clone();
        let mut application = wrapped(target.clone());
        application.spec.source = ApplicationSource::Bundled {
            artifact: "program".to_owned(),
        };
        application.registry_directory = Some(payload.clone());
        let mut applications = BTreeMap::from([
            ("primary".to_owned(), primary),
            ("wrapped".to_owned(), application),
        ]);
        bind_application_launchers(&mut applications).unwrap();
        let application = applications["wrapped"].clone();
        assert_eq!(application.registry_directory.as_ref(), Some(&payload));
        assert_eq!(
            application.launcher_registry_directory.as_ref(),
            Some(&launcher)
        );
        let mut retired = vec![payload.clone(), launcher.clone(), unused.clone()];

        // Preparation workers retain exactly the paths they may still exec.
        let worker_custody = application.registry_directories().into_iter().collect();
        cleanup_retired_application_directories(&mut retired, &current, &worker_custody);
        assert!(target.is_file() && holder.is_file());
        assert!(!unused.exists());

        let mut launch = pending(application, &root.path().join("runtime"));
        let pending_custody = application_registry_directories_in_custody(
            std::iter::empty(),
            std::iter::once(&launch),
        );
        cleanup_retired_application_directories(&mut retired, &current, &pending_custody);
        assert!(target.is_file() && holder.is_file());

        // A newer registry binds its own primary; the old launch never looks
        // that primary up again, even when asking for its first helper later.
        let newer = applications.get_mut("primary").unwrap();
        newer.executable = current.join("holder");
        newer.registry_directory = Some(current.clone());
        newer.build_id = Some("new-primary-build".to_owned());
        bind_application_launchers(&mut applications).unwrap();
        let snapshot = launch
            .application
            .cooperation_host_launcher
            .clone()
            .unwrap();
        let helper = snapshot.application();
        assert_eq!(helper.executable, holder);
        assert_eq!(helper.spec, original_primary);
        assert_eq!(helper.build_id.as_deref(), Some("old-primary-build"));
        assert_eq!(helper.registry_directories(), vec![launcher.clone()]);

        // The child takes both fields when the pending launch is consumed.
        let running = [
            launch.application.registry_directory.take(),
            launch.application.launcher_registry_directory.take(),
        ];
        drop(launch);
        let running_custody =
            application_registry_directories_in_custody(running.iter(), std::iter::empty());
        cleanup_retired_application_directories(&mut retired, &current, &running_custody);
        assert!(target.is_file() && holder.is_file());

        // Once the child ends, only its helper's old primary remains leased.
        drop(running);
        let helper_custody = helper.registry_directories().into_iter().collect();
        cleanup_retired_application_directories(&mut retired, &current, &helper_custody);
        assert!(!payload.exists());
        assert!(holder.is_file());
        cleanup_retired_application_directories(&mut retired, &current, &BTreeSet::new());
        assert!(retired.is_empty());
        assert!(!launcher.exists());
        assert!(current.is_dir());
    }

    #[test]
    fn wrapped_images_remain_distinct_after_registry_unlink() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let launcher = directory.path().join("holder");
        let target = directory.path().join("target");
        const LAUNCHER: &[u8] = b"launcher image";
        const TARGET: &[u8] = b"application image";
        seeddesk_atomic_file::write(&launcher, LAUNCHER).unwrap();
        seeddesk_atomic_file::write(&target, TARGET).unwrap();
        let mut application = wrapped(target.clone());
        application.launcher_executable = Some(launcher.clone());
        let retained = active_application_executable_identity(&application).unwrap();
        let target_identity = executable_identity(&retained.application_image).unwrap();
        assert_ne!(retained.launcher, target_identity);
        fs::remove_file(&launcher).unwrap();
        fs::remove_file(&target).unwrap();
        drop(application);
        for (image, identity, expected) in [
            (&retained.launcher_image, retained.launcher, LAUNCHER),
            (&retained.application_image, target_identity, TARGET),
        ] {
            assert_eq!(executable_identity(image).unwrap(), identity);
            assert_eq!(image.metadata().unwrap().nlink(), 0);
            let mut bytes = vec![0; expected.len()];
            image.read_exact_at(&mut bytes, 0).unwrap();
            assert_eq!(bytes, expected);
        }
    }

    #[test]
    fn original_argv_rejects_nul_before_command_can_replace_it() {
        seeddesk_test_seal::seal_test!();
        let mut application = wrapped(PathBuf::from("/retained/target"));
        application.launcher_executable = Some(PathBuf::from("/retained/holder"));
        application.spec.launcher.as_mut().unwrap().arguments = vec!["bad\0prefix".to_owned()];
        assert!(command(&application, ApplicationHalf::Window).is_err());
        application
            .spec
            .launcher
            .as_mut()
            .unwrap()
            .arguments
            .clear();
        application.spec.arguments = vec![ApplicationValue::Literal {
            text: "bad\0target-argument".to_owned(),
        }];
        assert!(command(&application, ApplicationHalf::Window).is_err());
    }

    #[test]
    fn direct_images_survive_registry_rename_replacement_and_unlink() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let registry = directory.path().join("registry");
        fs::create_dir(&registry).unwrap();
        let executable = registry.join("program");
        const ORIGINAL: &[u8] = b"#!/bin/sh\nprintf 'original image\\n'\n";
        const REPLACEMENT: &[u8] = b"#!/bin/sh\nprintf 'replacement image\\n'\n";
        seeddesk_atomic_file::write(&executable, ORIGINAL).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let application = ActiveApplication {
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            spec: ApplicationSpec {
                launcher: None,
                id: "direct-program".to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: "program".to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
            executable,
            registry_directory: Some(registry.clone()),
            build_id: None,
            app_sandbox: None,
        };
        let original = fs::metadata(&application.executable).unwrap();
        let expected = (original.dev(), original.ino());
        let retained = active_application_executable_identity(&application).unwrap();
        assert_eq!(retained.launcher, expected);

        let retired_registry = directory.path().join("retired-registry");
        fs::rename(&registry, &retired_registry).unwrap();
        fs::create_dir(&registry).unwrap();
        seeddesk_atomic_file::write(&application.executable, REPLACEMENT).unwrap();
        let replacement = active_application_executable_identity(&application).unwrap();
        assert_ne!(replacement.launcher, expected);
        fs::remove_file(retired_registry.join("program")).unwrap();
        fs::remove_dir(&retired_registry).unwrap();
        drop(application);

        for image in [&retained.launcher_image, &retained.application_image] {
            assert_eq!(executable_identity(image).unwrap(), expected);
            assert_eq!(image.metadata().unwrap().nlink(), 0);
            let mut bytes = vec![0; ORIGINAL.len()];
            image.read_exact_at(&mut bytes, 0).unwrap();
            assert_eq!(bytes, ORIGINAL);
        }
        for image in [&replacement.launcher_image, &replacement.application_image] {
            assert_eq!(executable_identity(image).unwrap(), replacement.launcher);
            let mut bytes = vec![0; REPLACEMENT.len()];
            image.read_exact_at(&mut bytes, 0).unwrap();
            assert_eq!(bytes, REPLACEMENT);
        }
    }
}

#[cfg(test)]
mod crash_incident_tests {
    use super::*;

    #[test]
    fn an_external_repository_apps_ending_records_no_crash_incident() {
        let failed = ApplicationExitOutcome::ExitCode { code: 1 };
        assert!(
            records_crash_incident(&failed, false, false, false),
            "a co-developed or built-in app's failure is investigated"
        );
        assert!(
            !records_crash_incident(&failed, false, false, true),
            "an external repository's app records no incident"
        );
        for outcome in [
            ApplicationExitOutcome::ExitCode { code: 1 },
            ApplicationExitOutcome::Signal { signal: 11 },
            ApplicationExitOutcome::WaitFailed {},
        ] {
            assert!(records_crash_incident(&outcome, false, false, false));
            assert!(!records_crash_incident(&outcome, true, false, false));
            assert!(!records_crash_incident(&outcome, false, true, false));
            assert!(!records_crash_incident(&outcome, false, false, true));
        }
        for stopped in [
            ApplicationExitOutcome::Success {},
            ApplicationExitOutcome::Signal { signal: 1 },
            ApplicationExitOutcome::Signal { signal: 2 },
            ApplicationExitOutcome::Signal { signal: 15 },
        ] {
            assert!(!records_crash_incident(&stopped, false, false, false));
            assert!(!records_crash_incident(&stopped, false, false, true));
        }
    }
}

#[cfg(test)]
mod launch_failure_tests {
    use super::*;

    #[test]
    fn launch_failure_causes_keep_preparation_errors_distinct_from_missing_programs() {
        seeddesk_test_seal::seal_test!();
        for kind in [
            ApplicationLaunchFailureKind::UnknownApplication,
            ApplicationLaunchFailureKind::ProgramUnavailable,
            ApplicationLaunchFailureKind::Busy,
            ApplicationLaunchFailureKind::PreparationFailed,
        ] {
            let error = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
                .context(LaunchFailureCause(kind))
                .context("a diagnostic-only outer context");
            assert_eq!(application_launch_failure_kind(&error), kind);
        }
        assert_eq!(
            application_launch_failure_kind(&anyhow!("an internal diagnostic")),
            ApplicationLaunchFailureKind::StartFailed
        );
    }
}

#[cfg(test)]
mod launch_admission_tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[test]
    fn admission_byte_requires_the_exact_launch_birth_and_live_image() {
        seeddesk_test_seal::seal_test!();
        let pid = std::process::id();
        // SAFETY: pidfd_open reads no caller memory and returns a new fd for
        // this test's own live process, which cannot exit during the call.
        let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        assert!(descriptor >= 0, "{}", io::Error::last_os_error());
        // SAFETY: the successful syscall returned this newly owned fd.
        let process = unsafe { OwnedFd::from_raw_fd(descriptor as i32) };
        let instance = DesktopApplicationInstance::Launch { serial: 17 };
        let (broker, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut admission = LaunchAdmission::for_pinned_process(
            seeddesk_core::socket_end::EndOnDrop::new(broker),
            instance,
            pid,
            process,
        )
        .unwrap();
        let subject = admission.subject;
        let image = fs::metadata("/proc/self/exe").unwrap();
        let identity = (image.dev(), image.ino());
        for (instance, subject, identity) in [
            (
                DesktopApplicationInstance::Launch { serial: 18 },
                subject,
                identity,
            ),
            (
                instance,
                seeddesk_core::service_principal::DelegatedProcessIdentity {
                    start_ticks: subject.start_ticks + 1,
                    ..subject
                },
                identity,
            ),
            (instance, subject, (identity.0, 0)),
        ] {
            assert!(admission.release_for(instance, subject, identity).is_err());
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        admission.release_for(instance, subject, identity).unwrap();
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).unwrap(), 1);
        assert_eq!(
            byte,
            [seeddesk_core::service_principal::SERVICE_LAUNCH_ADMITTED]
        );
        drop(admission);
        assert_eq!(peer.read(&mut byte).unwrap(), 0);
    }
}
