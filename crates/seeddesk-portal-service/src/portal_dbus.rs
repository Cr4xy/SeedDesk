//! The public desktop-portal objects served on one application's private bus.
//!
//! This process owns only public protocol and unprivileged media transport.
//! Every permission and source decision is made by the active desktop
//! generation through the credential-bearing `desktop_service` relay.

use std::{
    collections::{BTreeMap, BTreeSet},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use seeddesk_core::{
    desktop_protocol::{capture_device_size, DesktopCaptureSource},
    desktop_service,
};

use crate::{
    dbus::{Message, Value, INTROSPECTABLE_INTERFACE, PEER_INTERFACE, PROPERTIES_INTERFACE},
    dbus_endpoint::{
        self, answer_static_properties, dictionary, dispatch_owned_request, empty_dictionary,
        handle_path, has_signature, RequestArgsCheck, StaticProperties, DBUS_INVALID_ARGS,
        INVALID_ARGUMENT, NOT_ALLOWED, UNKNOWN_INTERFACE, UNKNOWN_PROPERTY,
    },
    portal::{self, CaptureApproval, PipeWireStream, PolicyCall, PolicyReply, Refusal},
    portal_documents::{self, CallerAccess, DocumentEndpoint, PreparedSelection},
};

mod background;
mod handle_history;
use handle_history::{HandleSet, History as HandleHistory};
mod camera;
pub mod desktop_service_relay;
pub mod dynamic_launcher;
#[path = "portal_eis.rs"]
mod eis;
pub mod email_compose;
#[path = "portal_network.rs"]
pub mod network;
pub mod notification;
mod open_uri;
mod pick_color;
#[path = "portal_print.rs"]
mod printing;
mod realtime;
#[path = "portal_remote.rs"]
mod remote;
mod shortcuts;
mod trash;
#[path = "portal_wallpaper.rs"]
mod wallpaper;
pub use camera::CameraCaller;
/// Methods whose caller must carry a bus-authenticated process incarnation.
/// Each new Background operation authenticates afresh, including SetStatus.
pub fn requires_caller_process(call: &Message) -> bool {
    call.path.as_deref() == Some(PORTAL_PATH)
        && (call.interface.as_deref() == Some(camera::INTERFACE)
            || call.interface.as_deref() == Some(desktop_service_relay::INTERFACE)
            || (call.interface.as_deref() == Some(notification::INTERFACE)
                && matches!(
                    call.member.as_deref(),
                    Some("AddNotification" | "RemoveNotification")
                ))
            || (call.interface.as_deref() == Some(background::INTERFACE)
                && matches!(
                    call.member.as_deref(),
                    Some("RequestBackground" | "SetStatus")
                )))
}
pub fn background_introspection() -> &'static str {
    background::INTROSPECTION
}
pub fn camera_introspection() -> &'static str {
    camera::INTROSPECTION
}

pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const REMOTE_INTERFACE: &str = "org.freedesktop.portal.RemoteDesktop";
pub const SCREENCAST_INTERFACE: &str = "org.freedesktop.portal.ScreenCast";
pub const SCREENSHOT_INTERFACE: &str = "org.freedesktop.portal.Screenshot";
pub const FILE_CHOOSER_INTERFACE: &str = "org.freedesktop.portal.FileChooser";
pub const PRINT_INTERFACE: &str = "org.freedesktop.portal.Print";
pub const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
pub const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";

const REQUEST_PREFIX: &str = "/org/freedesktop/portal/desktop/request";
const SESSION_PREFIX: &str = "/org/freedesktop/portal/desktop/session";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const RESPONSE_SUCCESS: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;
const RESPONSE_OTHER: u32 = 2;
const SESSION_VERSION: u32 = 1;
const ACTIVE_POLL: Duration = Duration::from_millis(100);
const PENDING_POLL: Duration = Duration::from_millis(10);
const CLEANUP_WORKERS: usize = 4;
/// Pause admission of new work while cleanup is busy. Closing existing live
/// objects remains admitted, with at most their cleanup and the bounded
/// in-flight request workers waiting behind these fixed cleanup workers.
const CLEANUP_ACCEPT_THRESHOLD: usize = 12;

pub const OPEN_URI_INTROSPECTION: &str = open_uri::INTROSPECTION;
pub const TRASH_INTROSPECTION: &str = trash::INTROSPECTION;

/// Whether this public method begins a new permission authority chain and
/// therefore needs the bus daemon's kernel-authenticated sender PID. Calls on
/// an existing request or session inherit the PID recorded at creation.
pub fn requires_caller_pid(call: &Message) -> bool {
    dynamic_launcher::requires_caller_pid(call)
        || (call.path.as_deref() == Some(PORTAL_PATH)
            && call.interface.as_deref() == Some(desktop_service_relay::INTERFACE))
        || call.path.as_deref() == Some(PORTAL_PATH)
            && matches!(
                (call.interface.as_deref(), call.member.as_deref()),
                (
                    Some(SCREENCAST_INTERFACE | REMOTE_INTERFACE | shortcuts::INTERFACE),
                    Some("CreateSession")
                ) | (
                    Some(open_uri::INTERFACE),
                    Some("OpenURI" | "OpenFile" | "OpenDirectory" | "SchemeSupported")
                ) | (Some(SCREENSHOT_INTERFACE), Some("Screenshot" | "PickColor"))
                    | (Some(PRINT_INTERFACE), Some("PreparePrint" | "Print"))
                    | (
                        Some(wallpaper::INTERFACE),
                        Some("SetWallpaperFile" | "SetWallpaperURI")
                    )
                    | (
                        Some(FILE_CHOOSER_INTERFACE),
                        Some("OpenFile" | "SaveFile" | "SaveFiles")
                    )
                    | (
                        Some(camera::INTERFACE),
                        Some("AccessCamera" | "OpenPipeWireRemote")
                    )
                    | (
                        Some(background::INTERFACE),
                        Some("RequestBackground" | "SetStatus")
                    )
                    | (Some(trash::INTERFACE), Some("TrashFile"))
            )
}

/// Carries the desktop service socket path rather than a UID so tests cannot address the live
/// session's consent picker. `PolicyEndpoint::for_session` is the sole derivation;
/// `PortalService::new` refuses the live socket in test builds.
#[derive(Clone)]
pub struct PolicyEndpoint(Arc<Path>);

impl PolicyEndpoint {
    pub fn for_session(uid: u32) -> Self {
        Self::at(desktop_service::socket_path(uid))
    }

    fn at(path: impl Into<PathBuf>) -> Self {
        Self(Arc::from(path.into()))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

struct CounterPermit {
    count: Arc<AtomicUsize>,
}

impl CounterPermit {
    /// Track cleanup owed by an already admitted object. Its lifetime is
    /// bounded by actual live objects, rather than a quota on those objects.
    fn track(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self {
            count: count.clone(),
        }
    }

    fn acquire(count: &Arc<AtomicUsize>, maximum: usize) -> Option<Self> {
        count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                (value < maximum).then_some(value + 1)
            })
            .ok()
            .map(|_| Self {
                count: count.clone(),
            })
    }
}

impl Drop for CounterPermit {
    fn drop(&mut self) {
        let previous = self.count.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "a counter permit must have been acquired");
    }
}

struct CleanupJob {
    policy: PolicyEndpoint,
    call: PolicyCall,
    origin_pid: Option<u32>,
    _permit: CounterPermit,
}

#[derive(Clone)]
struct CleanupExecutor {
    jobs: Sender<CleanupJob>,
    pending: Arc<AtomicUsize>,
}

impl CleanupExecutor {
    fn new() -> Self {
        let (jobs, queued) = mpsc::channel::<CleanupJob>();
        let queued = Arc::new(Mutex::new(queued));
        for _ in 0..CLEANUP_WORKERS {
            let queued = queued.clone();
            thread::spawn(move || loop {
                let job = {
                    let receiver = queued
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    receiver.recv()
                };
                let Ok(job) = job else {
                    break;
                };
                let _ = policy_call_with_timeout(
                    &job.policy,
                    &job.call,
                    None,
                    job.origin_pid,
                    portal::PORTAL_TRANSPORT_TIMEOUT,
                );
            });
        }
        Self {
            jobs,
            pending: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }

    fn submit(&self, policy: &PolicyEndpoint, call: PolicyCall, origin_pid: Option<u32>) {
        // Admission backpressure bounds speculative work. Every admitted
        // object may still close, including when many live sessions end in one
        // turn; dropping a cleanup here would leave its authority behind.
        let permit = CounterPermit::track(&self.pending);
        let _ = self.jobs.send(CleanupJob {
            policy: policy.clone(),
            call,
            origin_pid,
            _permit: permit,
        });
    }
}

struct PortalSession {
    owner: String,
    /// Kernel PID authenticated by the private bus at session creation, repeated on every relay
    /// call so the broker binds foreign bus connections to the real launch instead of the activated
    /// portal helper.
    origin_pid: Option<u32>,
    created: bool,
    selecting: bool,
    selected: bool,
    starting: bool,
    stream: Option<PipeWireStream>,
    remote: bool,
    devices_selecting: bool,
    devices_selected: bool,
    control: Option<remote::Control>,
    eis: Option<eis::Server>,
}

#[derive(Clone)]
enum RequestKind {
    Create { session: String },
    Select { session: String },
    Devices { session: String },
    Start { session: String },
    Screenshot,
    PickColor,
    FileChooser,
    Wallpaper,
    Print,
}

struct PortalRequest {
    owner: String,
    origin_pid: Option<u32>,
    kind: RequestKind,
    cancelled: Arc<AtomicBool>,
}

struct StartedStream {
    stream: PipeWireStream,
    sources: Vec<DesktopCaptureSource>,
    restore_token: Option<String>,
}

struct WrittenScreenshot {
    uri: String,
    /// Kept only until the successful Response is committed to the D-Bus
    /// connection. If Request.Close or sender disappearance wins that race,
    /// dropping the worker answer removes the otherwise discoverable file.
    path: Option<std::path::PathBuf>,
}

impl WrittenScreenshot {
    fn response_uri(&mut self) -> String {
        std::mem::take(&mut self.uri)
    }

    fn commit(&mut self) {
        self.path.take();
    }
}

impl Drop for WrittenScreenshot {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

enum WorkerOutcome {
    Remote(Result<Box<remote::StartedRemote>, (u32, String)>),
    Policy(Box<Result<PolicyReply, String>>),
    Stream(StreamResult),
    Screenshot(ScreenshotResult),
    Color(pick_color::ColorResult),
    FileChooser(FileChooserResult),
    Print(printing::PrintResult),
}

enum StreamResult {
    Started(Box<StartedStream>),
    Refused(Refusal),
    Failed,
}

enum ScreenshotResult {
    Written(WrittenScreenshot),
    Refused(Refusal),
    Failed,
}

struct PreparedFileSelection {
    documents: PreparedSelection,
    choices: Vec<(String, String)>,
    current_filter: Option<portal::FileChooserFilter>,
}

struct UnflushedFileSelection {
    owner: String,
    selection: PreparedFileSelection,
}

enum FileChooserResult {
    Chosen(Box<PreparedFileSelection>),
    Refused(Refusal),
    Failed,
}

#[derive(Debug)]
enum WorkFailure {
    Refused(Refusal),
    Failed(anyhow::Error),
}

struct WorkerAnswer {
    request: String,
    outcome: WorkerOutcome,
    /// Keeps the worker slot occupied until the dispatch loop has consumed
    /// the answer. This also makes `wait_duration` observe an answer queued in
    /// the tiny race between the worker sending it and finishing.
    _worker: CounterPermit,
}

struct WorkerContext {
    policy: PolicyEndpoint,
    answers: Sender<WorkerAnswer>,
    request: String,
    origin_pid: Option<u32>,
    cancelled: Arc<AtomicBool>,
    worker: CounterPermit,
    cleanup: CleanupExecutor,
}

pub struct PortalService {
    realtime: realtime::State,
    network: network::Monitor,
    notifications: notification::Service,
    notification_backend: Arc<notification::native::NativeBackend>,
    trash: trash::State,
    background: background::Background,
    camera: camera::Camera,
    printing: printing::State,
    shortcuts: shortcuts::Shortcuts,
    dynamic_launchers: dynamic_launcher::DynamicLaunchers,
    open_uri: open_uri::Service,
    email_compose: email_compose::service::Service,
    desktop_service_relay: desktop_service_relay::Relay,
    policy: PolicyEndpoint,
    documents: Option<DocumentEndpoint>,
    sessions: BTreeMap<String, PortalSession>,
    requests: BTreeMap<String, PortalRequest>,
    answers: Sender<WorkerAnswer>,
    arrived: Receiver<WorkerAnswer>,
    active_workers: Arc<AtomicUsize>,
    #[cfg(any(test, feature = "fault-injection"))]
    consumed_answers: u64,
    cleanup: CleanupExecutor,
    /// Exact one-use paths live until their unique sender disappears. Large
    /// histories spill off-thread; no lifetime quota or token recycling.
    used_handles: HandleHistory,
    /// Request paths owned by other portal interfaces on this connection; D-Bus object paths are
    /// global rather than interface-scoped, so ScreenCast/Screenshot must refuse tokens held by
    /// active Inhibit requests.
    external_request_handles: BTreeSet<String>,
    /// Signals caused synchronously by a method error. D-Bus has one method
    /// reply, so the accompanying Session.Closed is flushed by `poll` after
    /// that reply has been queued.
    deferred: Vec<Message>,
    /// Files named by successful Screenshot responses which are queued but
    /// have not yet been flushed into the application's private bus. Dropping
    /// this service deletes them; a complete flush commits them.
    unflushed_screenshots: Vec<WrittenScreenshot>,
    /// Document grants follow the same commit boundary as screenshot files.
    /// Before the response bytes reach the private bus, dropping one revokes
    /// only the permissions this unfinished request introduced.
    unflushed_file_selections: Vec<UnflushedFileSelection>,
}

impl PortalService {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(policy: PolicyEndpoint) -> Self {
        // SAFETY: getuid only reads this calling process's identity.
        let live = desktop_service::socket_path(unsafe { libc::getuid() });
        assert_ne!(
            policy.path(),
            live.as_path(),
            "a portal built for a test must not address the live session's desktop service"
        );
        let mut service = Self::new_with_documents(policy, None);
        service.printing.client = None;
        service.network.suppress_worker_for_test();
        service
    }

    /// The live portal's document service stands on the same private bus as
    /// the application. Tests use [`Self::new`] unless they deliberately
    /// provide a fake Documents service.
    pub fn new_for_bus(policy: PolicyEndpoint, socket: &Path, uid: u32) -> Self {
        Self::new_with_documents(policy, Some(DocumentEndpoint::new(socket, uid)))
    }

    fn new_with_documents(policy: PolicyEndpoint, documents: Option<DocumentEndpoint>) -> Self {
        // Test builds must never address the live desktop socket, because capture queries raise a
        // consent picker and swallow the user's keyboard on the host machine.
        #[cfg(test)]
        {
            // SAFETY: getuid always succeeds and reads nothing.
            let live = desktop_service::socket_path(unsafe { libc::getuid() });
            assert_ne!(
                policy.path(),
                live.as_path(),
                "a portal built for a test must not address the live session's desktop service"
            );
        }
        let (answers, arrived) = mpsc::channel();
        let notification_backend = Arc::new(notification::native::NativeBackend::new(
            policy.path().to_path_buf(),
        ));
        Self {
            notifications: notification::Service::with_backend(notification_backend.clone()),
            notification_backend,
            realtime: realtime::State::default(),
            network: network::Monitor::new(policy.clone()),
            trash: trash::State::for_policy(policy.clone()),
            background: background::Background::new(policy.clone()),
            camera: camera::Camera::new(policy.clone()),
            printing: printing::State {
                #[cfg(not(test))]
                client: Some(seeddesk_printing::Client::local()),
                ..printing::State::default()
            },
            shortcuts: shortcuts::Shortcuts::new(policy.clone()),
            // Enable only after exact source/image admission and consent are integrated.
            dynamic_launchers: dynamic_launcher::DynamicLaunchers::new(
                policy.clone(),
                crate::dynamic_launcher::wire::SUPPORTED_LAUNCHER_TYPES,
            ),
            open_uri: open_uri::Service::new(policy.clone(), documents.clone()),
            email_compose: email_compose::service::Service::for_policy(
                policy.clone(),
                documents.clone(),
            ),
            desktop_service_relay: desktop_service_relay::Relay::new(policy.clone()),
            policy,
            documents,
            sessions: BTreeMap::new(),
            requests: BTreeMap::new(),
            answers,
            arrived,
            active_workers: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(test, feature = "fault-injection"))]
            consumed_answers: 0,
            cleanup: CleanupExecutor::new(),
            used_handles: HandleHistory::default(),
            external_request_handles: BTreeSet::new(),
            deferred: Vec::new(),
            unflushed_screenshots: Vec::new(),
            unflushed_file_selections: Vec::new(),
        }
    }

    fn worker_permit(&self) -> Option<CounterPermit> {
        (self.cleanup.pending() < CLEANUP_ACCEPT_THRESHOLD)
            .then(|| CounterPermit::acquire(&self.active_workers, portal::MAX_PORTAL_REQUESTS))
            .flatten()
    }

    fn handles_available<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        paths.into_iter().all(|path| {
            !self.used_handles.contains(path) && !self.external_request_handles.contains(path)
        })
    }

    fn remember_handles<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        self.used_handles
            .extend(paths.into_iter().map(str::to_owned));
    }

    /// Restates the active request paths owned by the other interfaces served
    /// on this connection. The appearance service supplies only its own
    /// bounded inhibitor inventory; no application data is trusted here.
    pub fn replace_external_request_handles(&mut self, paths: impl IntoIterator<Item = String>) {
        self.external_request_handles = paths.into_iter().collect();
    }

    /// Whether a still-connected sender has spent this public path. Inhibit
    /// uses the same namespace and must not create an ambiguous object at a
    /// path which a delayed portal close could still name.
    pub fn handle_path_was_used(&self, path: &str) -> bool {
        self.used_handles.contains(path)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn remember_handle_for_test(&mut self, path: &str) {
        self.remember_handles([path]);
    }

    /// Handles portal-specific methods (leaving others to appearance). `caller_pid` is queried only
    /// for new authority chains and comes from the bus daemon, never application-supplied fields.
    pub fn handle_email_from(
        &mut self,
        call: &Message,
        service: &crate::dbus::Connection,
        bus: &Path,
    ) -> Option<Vec<Message>> {
        let messages = self.email_compose.handle_from(
            call,
            service,
            bus,
            &mut self.used_handles,
            &self.external_request_handles,
            seeddesk_locale::presentation::preferences().language,
        );
        self.finish_handle_dispatch(call, messages)
    }

    /// A failed exact-history lookup must never look like an ordinary token
    /// collision, nor let a new object escape without its one-use identity.
    pub fn handle_history_error(&self, call: &Message) -> Option<Message> {
        self.used_handles.take_error().map(|error| {
            eprintln!("portal_handle_history_failed error={error}");
            Message::error_to(
                call,
                "org.freedesktop.portal.Error.Failed",
                "The portal could not store or read its request history. Try again, or restart the application.",
            )
        })
    }

    fn finish_handle_dispatch(
        &self,
        call: &Message,
        messages: Option<Vec<Message>>,
    ) -> Option<Vec<Message>> {
        self.handle_history_error(call)
            .map(|error| vec![error])
            .or(messages)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn handle_from(&mut self, call: &Message, caller_pid: Option<u32>) -> Option<Vec<Message>> {
        self.handle_from_authenticated_caller(call, caller_pid, None)
    }
    pub fn handle_from_authenticated_caller(
        &mut self,
        call: &Message,
        caller_pid: Option<u32>,
        caller: Option<seeddesk_core::service_principal::DelegatedProcessIdentity>,
    ) -> Option<Vec<Message>> {
        let messages = self.dispatch_from_authenticated_caller(call, caller_pid, caller);
        self.finish_handle_dispatch(call, messages)
    }

    fn dispatch_from_authenticated_caller(
        &mut self,
        call: &Message,
        caller_pid: Option<u32>,
        caller: Option<seeddesk_core::service_principal::DelegatedProcessIdentity>,
    ) -> Option<Vec<Message>> {
        if let Some(answers) = self.desktop_service_relay.handle(call, caller, caller_pid) {
            return Some(answers);
        }
        if let Some(answers) = self.email_compose.handle_without_caller(
            call,
            &mut self.used_handles,
            &self.external_request_handles,
            seeddesk_locale::presentation::preferences().language,
        ) {
            return Some(answers);
        }
        if let Some(answers) = self
            .notifications
            .handle_from(call, caller, call.unix_fd_count())
        {
            return Some(answers);
        }
        // A legacy numeric PID never supplies Realtime's immutable caller
        // authority. The live holder uses handle_realtime_from instead.
        if let Some(answers) = self.handle_realtime_with(call, |_| None, realtime::spawn) {
            return Some(answers);
        }
        if let Some(answer) = self.network.handle(call) {
            return Some(answer);
        }
        if let Some(answer) = self.trash.handle(call, caller_pid, &self.active_workers) {
            return Some(answer);
        }
        if let Some(answer) = self.dynamic_launchers.handle(
            call,
            caller_pid,
            &mut self.used_handles,
            &self.external_request_handles,
        ) {
            return Some(answer);
        }
        if let Some(answer) = self.background.handle(
            call,
            caller,
            &mut self.used_handles,
            &self.external_request_handles,
        ) {
            return Some(answer);
        }
        if let Some(answer) = self.camera.handle(
            call,
            caller,
            &mut self.used_handles,
            &self.external_request_handles,
        ) {
            return Some(answer);
        }
        if let Some(answer) = self.open_uri.handle(
            call,
            caller_pid,
            &mut self.used_handles,
            &self.external_request_handles,
        ) {
            return Some(answer);
        }
        if let Some(answer) = self.shortcuts.handle(
            call,
            caller_pid,
            &mut self.used_handles,
            &self.external_request_handles,
        ) {
            return Some(answer);
        }
        if call.path.as_deref() == Some(PORTAL_PATH) {
            if call.interface.as_deref() == Some(REMOTE_INTERFACE) {
                return Some(vec![self.handle_remote(call, caller_pid)]);
            }
            if call.interface.as_deref() == Some(SCREENCAST_INTERFACE) {
                return Some(vec![self.handle_screencast(call, caller_pid)]);
            }
            if call.interface.as_deref() == Some(SCREENSHOT_INTERFACE) {
                return Some(vec![self.handle_screenshot(call, caller_pid)]);
            }
            if call.interface.as_deref() == Some(FILE_CHOOSER_INTERFACE) {
                return Some(vec![self.handle_file_chooser(call, caller_pid)]);
            }
            if call.interface.as_deref() == Some(wallpaper::INTERFACE) {
                return Some(vec![self.handle_wallpaper(call, caller_pid)]);
            }
            if call.interface.as_deref() == Some(PRINT_INTERFACE) {
                return Some(vec![self.handle_print(call, caller_pid)]);
            }
            if call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll") {
                let interface = call.body.first().and_then(Value::as_str);
                if matches!(
                    interface,
                    Some(
                        SCREENCAST_INTERFACE
                            | REMOTE_INTERFACE
                            | SCREENSHOT_INTERFACE
                            | FILE_CHOOSER_INTERFACE
                            | PRINT_INTERFACE
                            | wallpaper::INTERFACE
                            | trash::INTERFACE
                    )
                ) {
                    return Some(vec![portal_properties(call)]);
                }
            }
        }
        if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            let path = call.path.as_deref()?;
            if path == PORTAL_PATH {
                if !has_signature(call, "") {
                    return Some(vec![Message::error_to(
                        call,
                        DBUS_INVALID_ARGS,
                        "Introspection takes no arguments.",
                    )]);
                }
                let xml = crate::appearance::public_introspection().replacen(
                    "</node>",
                    &format!(
                        "{}\n{}\n</node>",
                        network::INTROSPECTION,
                        desktop_service_relay::INTROSPECTION
                    ),
                    1,
                );
                return Some(vec![Message::reply_to(call, vec![Value::Str(xml)])]);
            }
            let xml = if self.requests.contains_key(path) {
                REQUEST_INTROSPECTION
            } else if self.sessions.contains_key(path) {
                SESSION_INTROSPECTION
            } else {
                return None;
            };
            return Some(vec![Message::reply_to(
                call,
                vec![Value::Str(xml.to_owned())],
            )]);
        }
        if call.is(PEER_INTERFACE, "Ping")
            && call.path.as_deref().is_some_and(|path| {
                self.requests.contains_key(path) || self.sessions.contains_key(path)
            })
        {
            return Some(vec![Message::reply_to(call, Vec::new())]);
        }
        if call
            .path
            .as_deref()
            .is_some_and(|path| self.sessions.contains_key(path))
            && (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
        {
            return Some(vec![session_properties(call)]);
        }
        if call.interface.as_deref() == Some(REQUEST_INTERFACE) {
            return Some(self.close_request(call));
        }
        if call.interface.as_deref() == Some(SESSION_INTERFACE) {
            return Some(self.close_session(call));
        }
        None
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn handle(&mut self, call: &Message) -> Option<Vec<Message>> {
        self.handle_from(call, Some(std::process::id()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn receive_network_for_test(&self, body: &[u8]) -> Result<()> {
        self.network.receive_for_test(body)
    }

    /// A harness-only positive drain boundary: every outcome, including an
    /// owner-closed request, has been consumed and released its worker permit.
    /// No request identity, caller data, color or image enters this observation.
    fn note_consumed_answer(&mut self) {
        #[cfg(any(test, feature = "fault-injection"))]
        if !seeddesk_core::clock::behaviour_is_real() {
            self.consumed_answers = self.consumed_answers.saturating_add(1);
            eprintln!(
                "{{\"event\":\"portal_worker_answer_consumed\",\"pid\":{},\"consumed\":{}}}",
                std::process::id(),
                self.consumed_answers
            );
        }
    }

    /// Delivers completed asynchronous work and notices dead producers. Every
    /// returned signal is already directed to the handle owner.
    pub fn poll(&mut self) -> Vec<Message> {
        self.expire_print_tokens(None);
        let mut messages = std::mem::take(&mut self.deferred);
        messages.extend(self.notifications.poll());
        for delivery in self.notification_backend.take_actions() {
            if let Ok(Some(message)) = delivery.emit(&self.notifications) {
                messages.push(message);
            }
        }
        self.notification_backend.take_watch_ended();
        messages.extend(self.realtime.poll());
        messages.extend(self.network.poll());
        messages.extend(self.shortcuts.poll());
        messages.extend(self.dynamic_launchers.poll());
        messages.extend(self.open_uri.poll());
        messages.extend(
            self.email_compose
                .poll(seeddesk_locale::presentation::preferences().language),
        );
        messages.extend(self.camera.poll());
        messages.extend(self.trash.poll());
        messages.extend(self.background.poll());
        while let Ok(answer) = self.arrived.try_recv() {
            let Some(request) = self.requests.remove(&answer.request) else {
                // Request.Close won the race. Dropping an answer also drops a
                // newly created PipeWire graph before any descriptor escapes.
                drop(answer);
                self.note_consumed_answer();
                continue;
            };
            if request.cancelled.load(Ordering::Acquire) {
                drop(answer);
                self.note_consumed_answer();
                continue;
            }
            match (request.kind, answer.outcome) {
                (RequestKind::Wallpaper, WorkerOutcome::Policy(outcome)) => {
                    let (code, results) = response_for_policy(*outcome);
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                }
                (RequestKind::Print, WorkerOutcome::Print(outcome)) => {
                    messages.push(self.print_response(
                        &answer.request,
                        &request.owner,
                        request.origin_pid,
                        outcome,
                    ))
                }
                (RequestKind::Create { session }, WorkerOutcome::Policy(outcome)) => {
                    let (code, results) = response_for_policy(*outcome);
                    if code == RESPONSE_SUCCESS {
                        if let Some(session_state) = self.sessions.get_mut(&session) {
                            session_state.created = true;
                        }
                    } else {
                        self.sessions.remove(&session);
                        // The generation may have created the session before a reply was lost or
                        // rejected; retire authority on every non-success path (closing an absent
                        // or refused session is deliberately idempotent).
                        self.cleanup.submit(
                            &self.policy,
                            PolicyCall::CloseSession {
                                session_handle: session.clone(),
                            },
                            request.origin_pid,
                        );
                    }
                    let results = if code == RESPONSE_SUCCESS {
                        // Public ScreenCast ABI encodes session_handle as string rather than object
                        // path for compatibility.
                        dictionary(vec![("session_handle", Value::Str(session))])
                    } else {
                        results
                    };
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                }
                (RequestKind::Select { session }, WorkerOutcome::Policy(outcome)) => {
                    let (code, results) = response_for_policy(*outcome);
                    if let Some(session_state) = self.sessions.get_mut(&session) {
                        session_state.selecting = false;
                        session_state.selected = code == RESPONSE_SUCCESS;
                    }
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                    if code != RESPONSE_SUCCESS {
                        messages.extend(self.end_session(&session, Some(&request.owner)));
                    }
                }
                (RequestKind::Devices { session }, WorkerOutcome::Policy(outcome)) => {
                    let (code, results) = response_for_policy(*outcome);
                    if let Some(s) = self.sessions.get_mut(&session) {
                        s.devices_selecting = false;
                        s.devices_selected = code == RESPONSE_SUCCESS;
                    }
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                    if code != RESPONSE_SUCCESS {
                        messages.extend(self.end_session(&session, Some(&request.owner)));
                    }
                }
                (RequestKind::Start { session }, WorkerOutcome::Remote(outcome)) => match outcome {
                    Ok(started) => {
                        let remote::StartedRemote { control, video } = *started;
                        let mut results = vec![
                            (
                                "devices",
                                Value::Uint32(
                                    control
                                        .as_ref()
                                        .map_or(0, |control| control.configuration.devices),
                                ),
                            ),
                            ("clipboard_enabled", Value::Bool(false)),
                        ];
                        let video = video.map(|started| {
                            results.push((
                                "streams",
                                stream_response(&started.sources, &started.stream.nodes),
                            ));
                            if let Some(token) = started.restore_token {
                                results.push((
                                    "persist_mode",
                                    Value::Uint32(portal::PERSIST_UNTIL_REVOKED),
                                ));
                                results.push(("restore_token", Value::Str(token)));
                            }
                            started.stream
                        });
                        if let Some(s) = self.sessions.get_mut(&session) {
                            s.starting = false;
                            s.stream = video;
                            s.control = control;
                        }
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            RESPONSE_SUCCESS,
                            dictionary(results),
                        ));
                    }
                    Err((code, _)) => {
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            code,
                            empty_dictionary(),
                        ));
                        messages.extend(self.end_session(&session, Some(&request.owner)));
                    }
                },
                (RequestKind::Start { session }, WorkerOutcome::Stream(outcome)) => match outcome {
                    StreamResult::Started(started) => {
                        let StartedStream {
                            stream,
                            sources,
                            restore_token,
                        } = *started;
                        let streams = stream_response(&sources, &stream.nodes);
                        if let Some(session_state) = self.sessions.get_mut(&session) {
                            session_state.starting = false;
                            session_state.stream = Some(stream);
                        }
                        let mut results = vec![("streams", streams)];
                        if let Some(token) = restore_token {
                            results.push((
                                "persist_mode",
                                Value::Uint32(portal::PERSIST_UNTIL_REVOKED),
                            ));
                            results.push(("restore_token", Value::Str(token)));
                        }
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            RESPONSE_SUCCESS,
                            dictionary(results),
                        ));
                    }
                    StreamResult::Refused(reason) => {
                        let code = if matches!(reason, Refusal::Cancelled | Refusal::Locked) {
                            RESPONSE_CANCELLED
                        } else {
                            RESPONSE_OTHER
                        };
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            code,
                            empty_dictionary(),
                        ));
                        messages.extend(self.end_session(&session, Some(&request.owner)));
                    }
                    StreamResult::Failed => {
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            RESPONSE_OTHER,
                            empty_dictionary(),
                        ));
                        messages.extend(self.end_session(&session, Some(&request.owner)));
                    }
                },
                (RequestKind::PickColor, WorkerOutcome::Color(outcome)) => {
                    let (code, results) = pick_color::response(outcome);
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                }
                (RequestKind::Screenshot, WorkerOutcome::Screenshot(outcome)) => match outcome {
                    ScreenshotResult::Written(mut written) => {
                        let uri = written.response_uri();
                        self.unflushed_screenshots.push(written);
                        messages.push(response_signal(
                            &answer.request,
                            &request.owner,
                            RESPONSE_SUCCESS,
                            dictionary(vec![("uri", Value::Str(uri))]),
                        ));
                    }
                    ScreenshotResult::Refused(reason) => messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        if matches!(reason, Refusal::Cancelled | Refusal::Locked) {
                            RESPONSE_CANCELLED
                        } else {
                            RESPONSE_OTHER
                        },
                        empty_dictionary(),
                    )),
                    ScreenshotResult::Failed => messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        RESPONSE_OTHER,
                        empty_dictionary(),
                    )),
                },
                (RequestKind::FileChooser, WorkerOutcome::FileChooser(outcome)) => match outcome {
                    FileChooserResult::Chosen(chosen) => {
                        let chosen = *chosen;
                        messages.push(file_selection_response(
                            &answer.request,
                            &request.owner,
                            &chosen.documents.uris,
                            &chosen.choices,
                            chosen.current_filter.as_ref(),
                        ));
                        self.unflushed_file_selections.push(UnflushedFileSelection {
                            owner: request.owner,
                            selection: chosen,
                        });
                    }
                    FileChooserResult::Refused(reason) => messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        if matches!(reason, Refusal::Cancelled | Refusal::Locked) {
                            RESPONSE_CANCELLED
                        } else {
                            RESPONSE_OTHER
                        },
                        empty_dictionary(),
                    )),
                    FileChooserResult::Failed => messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        RESPONSE_OTHER,
                        empty_dictionary(),
                    )),
                },
                (_, WorkerOutcome::Policy(outcome)) => {
                    let (code, results) = response_for_policy(*outcome);
                    messages.push(response_signal(
                        &answer.request,
                        &request.owner,
                        code,
                        results,
                    ));
                }
                _ => messages.push(response_signal(
                    &answer.request,
                    &request.owner,
                    RESPONSE_OTHER,
                    empty_dictionary(),
                )),
            }
            drop(answer._worker);
            self.note_consumed_answer();
        }

        messages.extend(self.poll_remote());
        let ended: Vec<_> = self
            .sessions
            .iter_mut()
            .filter_map(|(path, session)| {
                let cause = session
                    .stream
                    .as_mut()
                    .and_then(PipeWireStream::end_cause)?;
                Some((path.clone(), session.owner.clone(), cause))
            })
            .collect();
        for (path, owner, cause) in ended {
            eprintln!("portal_stream_ended cause={cause}");
            messages.extend(self.end_session(&path, Some(&owner)));
        }
        messages
    }

    /// Commits response-owned files and document grants only after every queued response byte
    /// reaches the private D-Bus daemon; connection failure drops the service and revokes
    /// unannounced grants.
    pub fn messages_flushed(&mut self) {
        self.dynamic_launchers.messages_flushed();
        for screenshot in &mut self.unflushed_screenshots {
            screenshot.commit();
        }
        self.unflushed_screenshots.clear();
        for selection in &mut self.unflushed_file_selections {
            selection.selection.documents.commit();
        }
        self.unflushed_file_selections.clear();
    }

    pub fn wake_descriptors(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        self.camera
            .wake_descriptor()
            .into_iter()
            .chain(self.notifications.wake_fd())
            .chain(self.notification_backend.wake_fd())
            .chain(self.dynamic_launchers.wake_fd())
            .collect()
    }
    pub fn wait_duration(&self) -> Option<Duration> {
        let existing = if !self.deferred.is_empty() {
            Some(Duration::ZERO)
        } else if self.shortcuts.active()
            || self.realtime.has_pending()
            || self.open_uri.active()
            || self.email_compose.active()
            || self.camera.pending()
            || !self.requests.is_empty()
            || self.active_workers.load(Ordering::Acquire) > self.trash.retained_count()
            || self.cleanup.pending() != 0
            || self.sessions.values().any(|s| s.control.is_some())
        {
            Some(PENDING_POLL)
        } else if !self.printing.tokens.is_empty() {
            Some(Duration::from_secs(1))
        } else if self
            .sessions
            .values()
            .any(|session| session.stream.is_some())
        {
            Some(ACTIVE_POLL)
        } else {
            None
        };
        existing
            .into_iter()
            .chain(self.notifications.wait_duration())
            .chain(self.notification_backend.wait_duration())
            .chain(self.trash.wait_duration())
            .chain(self.background.wait_duration())
            .chain(self.dynamic_launchers.wait_duration())
            .min()
    }

    /// Withdraws all objects and media capabilities on bus disconnect, repeating origins because an
    /// untrusted same-UID process may connect to another launch's bus and only the broker maps PIDs
    /// to trusted launches.
    pub fn disconnect(&mut self) {
        self.notifications.disconnect();
        self.realtime.disconnect();
        self.network.disconnect();
        self.trash.disconnect();
        self.dynamic_launchers.disconnect();
        self.background.disconnected(None);
        self.camera.disconnected(None);
        let print_owners = self
            .printing
            .tokens
            .values()
            .map(|p| p.owner.clone())
            .collect::<BTreeSet<_>>();
        for owner in print_owners {
            self.expire_print_tokens(Some(&owner));
        }
        self.shortcuts.disconnected(None);
        self.open_uri.disconnected(None);
        self.email_compose.disconnected(None);
        self.unflushed_file_selections.clear();
        let origins = self
            .requests
            .values()
            .map(|request| request.origin_pid)
            .chain(self.sessions.values().map(|session| session.origin_pid))
            .collect::<BTreeSet<_>>();
        for request in self.requests.values() {
            request.cancelled.store(true, Ordering::Release);
        }
        self.requests.clear();
        self.sessions.clear();
        self.used_handles.clear();
        for origin_pid in origins {
            let _ = policy_call_with_timeout(
                &self.policy,
                &PolicyCall::CloseApplication,
                None,
                origin_pid,
                portal::PORTAL_TRANSPORT_TIMEOUT,
            );
        }
    }

    /// Applies the shared Session rule for one D-Bus peer disappearing. The
    /// private bus may carry several processes from the same trusted launch;
    /// only the vanished unique name's objects are withdrawn here.
    pub fn sender_disconnected(&mut self, owner: &str) {
        self.used_handles.retire_sender(owner);
        self.notifications.sender_disconnected(owner);
        self.realtime.sender_disconnected(owner);
        self.network.sender_disconnected(owner);
        self.trash.sender_disconnected(owner);
        self.dynamic_launchers.sender_disconnected(owner);
        self.background.disconnected(Some(owner));
        self.camera.disconnected(Some(owner));
        self.expire_print_tokens(Some(owner));
        self.shortcuts.disconnected(Some(owner));
        self.open_uri.disconnected(Some(owner));
        self.email_compose.disconnected(Some(owner));
        self.unflushed_file_selections
            .retain(|selection| selection.owner != owner);
        let standalone = self
            .requests
            .iter()
            .filter(|(_, request)| {
                request.owner == owner
                    && matches!(
                        request.kind,
                        RequestKind::Screenshot
                            | RequestKind::PickColor
                            | RequestKind::FileChooser
                            | RequestKind::Print
                            | RequestKind::Wallpaper
                    )
            })
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in standalone {
            if let Some(request) = self.requests.remove(&path) {
                request.cancelled.store(true, Ordering::Release);
                self.cleanup.submit(
                    &self.policy,
                    PolicyCall::CancelRequest {
                        request_handle: path,
                    },
                    request.origin_pid,
                );
            }
        }
        let sessions = self
            .sessions
            .iter()
            .filter(|(_, session)| session.owner == owner)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in sessions {
            // There is no recipient for Closed after this unique name has
            // vanished. `end_session` still performs the exact policy and
            // media cleanup; its directed signal is deliberately discarded.
            drop(self.end_session(&path, Some(owner)));
        }
    }

    fn handle_screencast(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        match call.member.as_deref() {
            Some("CreateSession") => self.create_session(call, caller_pid),
            Some("SelectSources") => self.select_sources(call),
            Some("Start") => self.start(call),
            Some("OpenPipeWireRemote") => self.open_pipewire_remote(call),
            _ => unknown_method(call),
        }
    }

    fn create_session(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        if !has_signature(call, "a{sv}") {
            return invalid(call, "CreateSession requires one option dictionary");
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        // Without a bus-authenticated PID, the broker binds the request to this helper's
        // private-bus launch as an unknown application; consent is never skipped.
        let origin_pid = caller_pid.filter(|pid| *pid != 0);
        let Some(options) = exact_dictionary(call.body.first()) else {
            return invalid(call, "CreateSession requires one option dictionary");
        };
        let request_token = match option_token(options, "handle_token") {
            Ok(token) => token,
            Err(()) => return invalid(call, "handle_token is not a valid handle token"),
        };
        let session_token = match option_token(options, "session_handle_token") {
            Ok(token) => token,
            Err(()) => return invalid(call, "session_handle_token is not a valid handle token"),
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        let session = handle_path(SESSION_PREFIX, &owner, &session_token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(
                call,
                "the application has reached the pending portal request limit",
            );
        }
        if !self.handles_available([request.as_str(), session.as_str()]) {
            return invalid(call, "a portal handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str(), session.as_str()]);
        self.sessions.insert(
            session.clone(),
            PortalSession {
                owner: owner.clone(),
                origin_pid,
                created: false,
                selecting: false,
                selected: false,
                starting: false,
                stream: None,
                remote: call.interface.as_deref() == Some(REMOTE_INTERFACE),
                devices_selecting: false,
                devices_selected: false,
                control: None,
                eis: None,
            },
        );
        self.spawn_policy_request(
            request.clone(),
            owner,
            RequestKind::Create {
                session: session.clone(),
            },
            if call.interface.as_deref() == Some(REMOTE_INTERFACE) {
                PolicyCall::CreateRemoteSession {
                    request_handle: request.clone(),
                    session_handle: session,
                }
            } else {
                PolicyCall::CreateSession {
                    request_handle: request.clone(),
                    session_handle: session,
                }
            },
            origin_pid,
            worker,
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    fn select_sources(&mut self, call: &Message) -> Message {
        if !has_signature(call, "oa{sv}") {
            if let (Some(owner), Some(path)) = (
                call.sender.as_deref(),
                call.body.first().and_then(object_path),
            ) {
                self.close_invalid_select(path, owner);
            }
            return invalid(
                call,
                "SelectSources requires a session handle and option dictionary",
            );
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let Some(session_path) = call.body.first().and_then(object_path) else {
            return invalid(call, "SelectSources requires a session handle");
        };
        let Some(options) = exact_dictionary(call.body.get(1)) else {
            self.close_invalid_select(session_path, &owner);
            return invalid(call, "SelectSources requires an option dictionary");
        };
        let request_token = match option_token(options, "handle_token") {
            Ok(token) => token,
            Err(()) => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "handle_token is not a valid handle token");
            }
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        let source_types = match option_u32(options, "types", portal::SOURCE_MONITOR) {
            Ok(value)
                if value != 0 && value & !(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW) == 0 =>
            {
                value
            }
            _ => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "types requests an unsupported capture source");
            }
        };
        let multiple = match option_bool(options, "multiple", false) {
            Ok(value) => value,
            Err(()) => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "multiple must be a boolean");
            }
        };
        let cursor_mode = match option_u32(options, "cursor_mode", portal::CURSOR_HIDDEN) {
            Ok(portal::CURSOR_HIDDEN) => portal::CURSOR_HIDDEN,
            Ok(portal::CURSOR_EMBEDDED) => portal::CURSOR_EMBEDDED,
            _ => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "cursor_mode requests an unsupported cursor mode");
            }
        };
        let persist_mode = match option_u32(options, "persist_mode", portal::PERSIST_NONE) {
            Ok(value @ 0..=2) => value,
            _ => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "persist_mode is not a supported portal value");
            }
        };
        let restore_token = match options.entry("restore_token") {
            None => None,
            // A key this desktop never issued is not an error: the session
            // simply asks the person afresh.
            Some(Value::Str(token)) => {
                Some(token.clone()).filter(|token| portal::valid_restore_token(token))
            }
            Some(_) => {
                self.close_invalid_select(session_path, &owner);
                return invalid(call, "restore_token must be a string");
            }
        };
        let Some(session) = self.sessions.get(session_path) else {
            return invalid(call, "the ScreenCast session does not exist");
        };
        if session.owner != owner {
            return not_allowed(call, "the caller does not own this ScreenCast session");
        }
        if !session.created || session.selecting || session.selected {
            self.close_invalid_select(session_path, &owner);
            return invalid(call, "the ScreenCast session is not selectable");
        }
        let origin_pid = session.origin_pid;
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(call, "the application has reached the portal request limit");
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "the portal request handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str()]);
        self.sessions
            .get_mut(session_path)
            .expect("the validated session remains present")
            .selecting = true;
        self.spawn_policy_request(
            request.clone(),
            owner,
            RequestKind::Select {
                session: session_path.to_owned(),
            },
            PolicyCall::SelectSources {
                request_handle: request.clone(),
                session_handle: session_path.to_owned(),
                source_types,
                multiple,
                cursor_mode,
                persist_mode,
                restore_token,
            },
            origin_pid,
            worker,
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    fn start(&mut self, call: &Message) -> Message {
        if !has_signature(call, "osa{sv}") {
            return invalid(
                call,
                "Start requires a session handle, parent-window string, and option dictionary",
            );
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let Some(session_path) = call.body.first().and_then(object_path) else {
            return invalid(call, "Start requires a session handle");
        };
        if call.body.get(1).and_then(Value::as_str).is_none() {
            return invalid(call, "Start requires a parent-window string");
        }
        let Some(options) = exact_dictionary(call.body.get(2)) else {
            return invalid(call, "Start requires an option dictionary");
        };
        let request_token = match option_token(options, "handle_token") {
            Ok(token) => token,
            Err(()) => return invalid(call, "handle_token is not a valid handle token"),
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        let Some(session) = self.sessions.get(session_path) else {
            return invalid(call, "the ScreenCast session does not exist");
        };
        if session.owner != owner {
            return not_allowed(call, "the caller does not own this ScreenCast session");
        }
        if session.remote != (call.interface.as_deref() == Some(REMOTE_INTERFACE))
            || (if session.remote {
                !session.devices_selected
            } else {
                !session.selected
            })
            || session.starting
            || session.stream.is_some()
            || session.control.is_some()
        {
            return invalid(call, "the ScreenCast session is not startable");
        }
        let origin_pid = session.origin_pid;
        let remote = session.remote;
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(call, "the application has reached the portal request limit");
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "the portal request handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str()]);
        self.sessions
            .get_mut(session_path)
            .expect("the validated session remains present")
            .starting = true;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid,
                kind: RequestKind::Start {
                    session: session_path.to_owned(),
                },
                cancelled: cancelled.clone(),
            },
        );
        (if remote {
            remote::spawn_remote_worker
        } else {
            spawn_stream_worker
        })(
            WorkerContext {
                policy: self.policy.clone(),
                answers: self.answers.clone(),
                request: request.clone(),
                origin_pid,
                cancelled,
                worker,
                cleanup: self.cleanup.clone(),
            },
            session_path.to_owned(),
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    fn open_pipewire_remote(&mut self, call: &Message) -> Message {
        if !has_signature(call, "oa{sv}") {
            return invalid(
                call,
                "OpenPipeWireRemote requires a session handle and option dictionary",
            );
        }
        let Some(owner) = call.sender.as_deref() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let Some(session_path) = call.body.first().and_then(object_path) else {
            return invalid(call, "OpenPipeWireRemote requires a session handle");
        };
        if exact_dictionary(call.body.get(1)).is_none() {
            return invalid(call, "OpenPipeWireRemote requires an option dictionary");
        }
        let Some(session) = self.sessions.get_mut(session_path) else {
            return invalid(call, "the ScreenCast session does not exist");
        };
        if session.owner != owner {
            return not_allowed(call, "the caller does not own this ScreenCast session");
        }
        let Some(stream) = session.stream.as_mut() else {
            return invalid(call, "the ScreenCast session has not started");
        };
        let remote = match stream.take_remote() {
            Ok(remote) => remote,
            Err(_) => return not_allowed(call, "the PipeWire remote connection limit was reached"),
        };
        let mut reply = Message::reply_to(call, Vec::new());
        match reply.attach_unix_fd(remote) {
            Ok(value) => {
                reply.body.push(value);
                reply
            }
            Err(_) => Message::error_to(
                call,
                "org.freedesktop.DBus.Error.Failed",
                "the PipeWire remote could not be attached",
            ),
        }
    }

    fn handle_screenshot(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        if call.member.as_deref() == Some("PickColor") {
            return self.handle_pick_color(call, caller_pid);
        }
        if call.member.as_deref() != Some("Screenshot") {
            return unknown_method(call);
        }
        if !has_signature(call, "sa{sv}") {
            return invalid(
                call,
                "Screenshot requires a parent-window string and option dictionary",
            );
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let origin_pid = caller_pid.filter(|pid| *pid != 0);
        if call.body.first().and_then(Value::as_str).is_none() {
            return invalid(call, "Screenshot requires a parent-window string");
        }
        let Some(options) = exact_dictionary(call.body.get(1)) else {
            return invalid(call, "Screenshot requires an option dictionary");
        };
        let request_token = match option_token(options, "handle_token") {
            Ok(token) => token,
            Err(()) => return invalid(call, "handle_token is not a valid handle token"),
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        let interactive = match option_bool(options, "interactive", false) {
            Ok(value) => value,
            Err(()) => return invalid(call, "interactive must be a boolean"),
        };
        if option_bool(options, "modal", true).is_err() {
            return invalid(call, "Screenshot boolean options have the wrong type");
        }
        let target = 0;
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(call, "the application has reached the portal request limit");
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "the portal request handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str()]);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid,
                kind: RequestKind::Screenshot,
                cancelled: cancelled.clone(),
            },
        );
        spawn_screenshot_worker(
            WorkerContext {
                policy: self.policy.clone(),
                answers: self.answers.clone(),
                request: request.clone(),
                origin_pid,
                cancelled,
                worker,
                cleanup: self.cleanup.clone(),
            },
            interactive,
            target,
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    fn handle_file_chooser(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        if !matches!(
            call.member.as_deref(),
            Some("OpenFile" | "SaveFile" | "SaveFiles")
        ) {
            return unknown_method(call);
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let (request_token, chooser_request) = match parse_file_chooser_call(call) {
            Ok(parsed) => parsed,
            Err(message) => return invalid(call, &message),
        };
        let Some(origin_pid) = caller_pid.filter(|pid| *pid != 0) else {
            return not_allowed(call, "the file chooser caller could not be identified");
        };
        let access = match portal_documents::classify_caller(origin_pid) {
            Ok(access) => access,
            Err(_) => {
                return not_allowed(
                    call,
                    "the file chooser caller's filesystem access could not be identified",
                )
            }
        };
        if matches!(access, CallerAccess::Flatpak { .. }) && self.documents.is_none() {
            return not_allowed(call, "document access is unavailable for this sandbox");
        }
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(call, "the application has reached the portal request limit");
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "the portal request handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str()]);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid: Some(origin_pid),
                kind: RequestKind::FileChooser,
                cancelled: cancelled.clone(),
            },
        );
        spawn_file_chooser_worker(
            WorkerContext {
                policy: self.policy.clone(),
                answers: self.answers.clone(),
                request: request.clone(),
                origin_pid: Some(origin_pid),
                cancelled,
                worker,
                cleanup: self.cleanup.clone(),
            },
            self.documents.clone(),
            access,
            chooser_request,
            call.sender.clone().expect("authenticated caller"),
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }

    #[allow(clippy::result_large_err)] // Complete D-Bus error reply.
    fn validate_close<'a>(
        call: &'a Message,
        method_label: &str,
        object_label: &str,
    ) -> std::result::Result<&'a str, Message> {
        if call.member.as_deref() != Some("Close") {
            return Err(unknown_method(call));
        }
        if !call.body.is_empty() {
            return Err(Message::error_to(
                call,
                DBUS_INVALID_ARGS,
                &format!("{method_label} takes no arguments"),
            ));
        }
        call.path.as_deref().ok_or_else(|| {
            Message::error_to(
                call,
                UNKNOWN_OBJECT,
                &format!("the {object_label} object has no path"),
            )
        })
    }

    fn close_request(&mut self, call: &Message) -> Vec<Message> {
        let path = match Self::validate_close(call, "Request.Close", "request") {
            Ok(path) => path,
            Err(error) => return vec![error],
        };
        let Some(request) = self.requests.remove(path) else {
            return vec![Message::error_to(
                call,
                UNKNOWN_OBJECT,
                "the portal request is no longer open",
            )];
        };
        if call.sender.as_deref() != Some(request.owner.as_str()) {
            self.requests.insert(path.to_owned(), request);
            return vec![not_allowed(
                call,
                "the caller does not own this portal request",
            )];
        }
        request.cancelled.store(true, Ordering::Release);
        let mut messages = vec![Message::reply_to(call, Vec::new())];
        if matches!(
            request.kind,
            RequestKind::Screenshot
                | RequestKind::PickColor
                | RequestKind::FileChooser
                | RequestKind::Print
                | RequestKind::Wallpaper
        ) {
            self.cleanup.submit(
                &self.policy,
                PolicyCall::CancelRequest {
                    request_handle: path.to_owned(),
                },
                request.origin_pid,
            );
        } else if let RequestKind::Create { session }
        | RequestKind::Select { session }
        | RequestKind::Devices { session }
        | RequestKind::Start { session } = request.kind
        {
            messages.extend(self.end_session(&session, Some(&request.owner)));
        }
        messages
    }

    fn close_session(&mut self, call: &Message) -> Vec<Message> {
        let path = match Self::validate_close(call, "Session.Close", "session") {
            Ok(path) => path,
            Err(error) => return vec![error],
        };
        let Some(session) = self.sessions.get(path) else {
            return vec![Message::error_to(
                call,
                UNKNOWN_OBJECT,
                "the portal session is no longer open",
            )];
        };
        if call.sender.as_deref() != Some(session.owner.as_str()) {
            return vec![not_allowed(
                call,
                "the caller does not own this portal session",
            )];
        }
        let mut messages = vec![Message::reply_to(call, Vec::new())];
        messages.extend(self.end_session(path, call.sender.as_deref()));
        messages
    }

    fn end_session(&mut self, path: &str, expected_owner: Option<&str>) -> Vec<Message> {
        let Some(session) = self.sessions.remove(path) else {
            return Vec::new();
        };
        if expected_owner.is_some_and(|owner| owner != session.owner) {
            self.sessions.insert(path.to_owned(), session);
            return Vec::new();
        }
        let requests = self
            .requests
            .iter()
            .filter_map(|(request_path, request)| {
                let belongs = match &request.kind {
                    RequestKind::Create { session }
                    | RequestKind::Select { session }
                    | RequestKind::Devices { session }
                    | RequestKind::Start { session } => session == path,
                    RequestKind::Screenshot
                    | RequestKind::PickColor
                    | RequestKind::FileChooser
                    | RequestKind::Print
                    | RequestKind::Wallpaper => false,
                };
                belongs.then(|| request_path.clone())
            })
            .collect::<Vec<_>>();
        for request_path in requests {
            if let Some(request) = self.requests.remove(&request_path) {
                request.cancelled.store(true, Ordering::Release);
            }
        }
        self.cleanup.submit(
            &self.policy,
            PolicyCall::CloseSession {
                session_handle: path.to_owned(),
            },
            session.origin_pid,
        );
        session
            .created
            .then(|| closed_signal(path, &session.owner))
            .into_iter()
            .collect()
    }

    /// Applies ScreenCast's explicit invalid-SelectSources rule without ever
    /// letting a sender close another sender's guessed session path.
    fn close_invalid_select(&mut self, path: &str, owner: &str) {
        if self
            .sessions
            .get(path)
            .is_some_and(|session| session.owner == owner && session.created)
        {
            let closed = self.end_session(path, Some(owner));
            self.deferred.extend(closed);
        }
    }

    fn spawn_policy_request(
        &mut self,
        request: String,
        owner: String,
        kind: RequestKind,
        call: PolicyCall,
        origin_pid: Option<u32>,
        worker: CounterPermit,
    ) {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid,
                kind,
                cancelled: cancelled.clone(),
            },
        );
        let answers = self.answers.clone();
        let policy = self.policy.clone();
        let cleanup = self.cleanup.clone();
        thread::spawn(move || {
            let outcome =
                policy_call(&policy, &call, None, origin_pid).map_err(|error| format!("{error:#}"));
            if cancelled.load(Ordering::Acquire) {
                let cleanup_call = match &call {
                    PolicyCall::CreateSession { session_handle, .. }
                    | PolicyCall::CreateRemoteSession { session_handle, .. }
                    | PolicyCall::SelectDevices { session_handle, .. }
                    | PolicyCall::SelectSources { session_handle, .. } => {
                        Some(PolicyCall::CloseSession {
                            session_handle: session_handle.clone(),
                        })
                    }
                    _ => None,
                };
                if let Some(cleanup_call) = cleanup_call {
                    cleanup.submit(&policy, cleanup_call, origin_pid);
                }
            }
            let _ = answers.send(WorkerAnswer {
                request,
                outcome: WorkerOutcome::Policy(Box::new(outcome)),
                _worker: worker,
            });
        });
    }
}

fn policy_call(
    policy: &PolicyEndpoint,
    call: &PolicyCall,
    descriptor: Option<&OwnedFd>,
    origin_pid: Option<u32>,
) -> Result<PolicyReply> {
    policy_call_with_timeout(
        policy,
        call,
        descriptor,
        origin_pid,
        portal::PORTAL_POLICY_TIMEOUT,
    )
}

fn policy_call_with_timeout(
    policy: &PolicyEndpoint,
    call: &PolicyCall,
    descriptor: Option<&OwnedFd>,
    origin_pid: Option<u32>,
    timeout: Duration,
) -> Result<PolicyReply> {
    let body = portal::encode_policy_call(call.clone())?;
    let answer = desktop_service::call(policy.path(), &body, descriptor, origin_pid, timeout)
        .context("ask the desktop generation for portal policy")?;
    portal::decode_policy_reply(&answer)
}

/// Closing the request's connection withdraws it on the broker regardless of race order with
/// Request.Close.
fn policy_call_cancellable(
    policy: &PolicyEndpoint,
    call: &PolicyCall,
    origin_pid: Option<u32>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<PolicyReply> {
    policy_call_with_cancelled_descriptor(policy, call, None, origin_pid, timeout, cancelled)
}

fn policy_call_with_cancelled_descriptor(
    policy: &PolicyEndpoint,
    call: &PolicyCall,
    descriptor: Option<&OwnedFd>,
    origin_pid: Option<u32>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<PolicyReply> {
    let body = portal::encode_policy_call(call.clone())?;
    let answer = desktop_service::call_cancellable(
        policy.path(),
        &body,
        descriptor,
        origin_pid,
        timeout,
        cancelled,
    )
    .context("ask the desktop generation for portal policy")?;
    portal::decode_policy_reply(&answer)
}

/// The real setup sequence is shared with deterministic tests that supply a
/// graph owner and explicit policy completions, without launching host services.
trait CaptureGraph: Sized {
    type Ready;
    type Lease;
    fn add(&mut self, approval: &CaptureApproval, width: u32, height: u32) -> Result<OwnedFd>;
    fn finish(self, cancelled: &AtomicBool) -> Result<(Self::Ready, Self::Lease)>;
}

type StartedCaptureGraph<G> = (
    <G as CaptureGraph>::Ready,
    <G as CaptureGraph>::Lease,
    Vec<DesktopCaptureSource>,
);

fn begin_approved_stream(
    policy: &PolicyEndpoint,
    session: &str,
    capture: u64,
    output: &OwnedFd,
    origin_pid: Option<u32>,
    cancelled: &AtomicBool,
) -> Result<PolicyReply> {
    // Completes only after the broker renders the first frame and receives CaptureStarted (like
    // RemoteDesktop's BeginStream); keep setup bound and cancellation active so a slow first render
    // never revokes approval.
    policy_call_with_cancelled_descriptor(
        policy,
        &PolicyCall::BeginStream {
            session_handle: session.to_owned(),
            capture,
        },
        Some(output),
        origin_pid,
        portal::PORTAL_POLICY_TIMEOUT,
        cancelled,
    )
}

impl CaptureGraph for portal::PendingPipeWireStream {
    type Ready = PipeWireStream;
    type Lease = portal::PipeWireParentLease;

    fn add(&mut self, approval: &CaptureApproval, width: u32, height: u32) -> Result<OwnedFd> {
        self.add_stream(approval.capture, width, height, approval.frames_per_second)
    }

    fn finish(self, cancelled: &AtomicBool) -> Result<(Self::Ready, Self::Lease)> {
        self.finish_cancellable(cancelled)
    }
}

fn start_approved_graph<G: CaptureGraph>(
    reply: PolicyReply,
    cancelled: &AtomicBool,
    create: impl FnOnce(u64) -> Result<G>,
    mut begin: impl FnMut(u64, &OwnedFd) -> Result<PolicyReply>,
) -> std::result::Result<StartedCaptureGraph<G>, WorkFailure> {
    let approvals = match reply {
        PolicyReply::CaptureApproved {
            capture,
            source,
            cursor_mode,
            scale_percent,
            frames_per_second,
        } => {
            vec![CaptureApproval {
                capture,
                source,
                cursor_mode,
                scale_percent,
                frames_per_second,
            }]
        }
        PolicyReply::CapturesApproved { streams } => streams,
        PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
        _ => {
            return Err(WorkFailure::Failed(anyhow!(
                "the ScreenCast request returned an unexpected policy outcome"
            )))
        }
    };
    let first = approvals
        .first()
        .ok_or_else(|| WorkFailure::Failed(anyhow!("the approved source set is empty")))?;
    let mut captures = BTreeSet::new();
    for approval in &approvals {
        if !captures.insert(approval.capture)
            || approval.scale_percent == 0
            || approval.source.region().width <= 0
            || approval.source.region().height <= 0
            || approval.frames_per_second == 0
        {
            return Err(WorkFailure::Failed(anyhow!(
                "the approved source set is invalid"
            )));
        }
    }
    let check_cancelled = || {
        if cancelled.load(Ordering::Acquire) {
            Err(WorkFailure::Refused(Refusal::Cancelled))
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    let mut graph = create(first.capture).map_err(WorkFailure::Failed)?;
    for approval in &approvals {
        check_cancelled()?;
        let (width, height) = capture_device_size(approval.source.region(), approval.scale_percent);
        let width = u32::try_from(width)
            .context("approved capture width is invalid")
            .map_err(WorkFailure::Failed)?;
        let height = u32::try_from(height)
            .context("approved capture height is invalid")
            .map_err(WorkFailure::Failed)?;
        let output = graph
            .add(approval, width, height)
            .map_err(WorkFailure::Failed)?;
        check_cancelled()?;
        match begin(approval.capture, &output).map_err(|error| {
            if cancelled.load(Ordering::Acquire) {
                WorkFailure::Refused(Refusal::Cancelled)
            } else {
                WorkFailure::Failed(error)
            }
        })? {
            PolicyReply::StreamStarted {
                width: actual_width,
                height: actual_height,
            } if (actual_width, actual_height) == (width, height) => {}
            PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
            _ => {
                return Err(WorkFailure::Failed(anyhow!(
                    "the broker did not start the approved PipeWire stream"
                )))
            }
        }
        // Only the broker may keep the writer once this source is installed.
        drop(output);
        check_cancelled()?;
    }
    let (stream, lease) = graph.finish(cancelled).map_err(|error| {
        if cancelled.load(Ordering::Acquire) {
            WorkFailure::Refused(Refusal::Cancelled)
        } else {
            WorkFailure::Failed(error)
        }
    })?;
    check_cancelled()?;
    Ok((
        stream,
        lease,
        approvals
            .into_iter()
            .map(|approval| approval.source)
            .collect(),
    ))
}

fn spawn_stream_worker(context: WorkerContext, session: String) {
    let WorkerContext {
        policy,
        answers,
        request,
        origin_pid,
        cancelled,
        worker,
        cleanup,
    } = context;
    thread::spawn(move || {
        let work =
            || -> std::result::Result<(StartedStream, portal::PipeWireParentLease), WorkFailure> {
                if cancelled.load(Ordering::Acquire) {
                    return Err(WorkFailure::Refused(Refusal::Cancelled));
                }
                let approval = policy_call_cancellable(
                    &policy,
                    &PolicyCall::Start {
                        request_handle: request.clone(),
                        session_handle: session.clone(),
                    },
                    origin_pid,
                    portal::PORTAL_POLICY_TIMEOUT,
                    &cancelled,
                )
                .map_err(|error| {
                    if cancelled.load(Ordering::Acquire) {
                        WorkFailure::Refused(Refusal::Cancelled)
                    } else {
                        WorkFailure::Failed(error)
                    }
                })?;
                let (approval, restore_token) = match approval {
                    portal::PolicyReply::Remembered {
                        restore_token,
                        approval,
                    } => (*approval, Some(restore_token)),
                    approval => (approval, None),
                };
                let (stream, parent_lease, sources) = start_approved_graph(
                    approval,
                    &cancelled,
                    portal::start_pipewire_graph,
                    |capture, output| {
                        begin_approved_stream(
                            &policy, &session, capture, output, origin_pid, &cancelled,
                        )
                    },
                )?;
                Ok((
                    StartedStream {
                        stream,
                        sources,
                        restore_token,
                    },
                    parent_lease,
                ))
            };
        let (outcome, parent_lease) = match work() {
            Ok((started, parent_lease)) => {
                (StreamResult::Started(Box::new(started)), Some(parent_lease))
            }
            Err(WorkFailure::Refused(reason)) => (StreamResult::Refused(reason), None),
            Err(WorkFailure::Failed(error)) => {
                // Keep the backend cause before the standard public response
                // reduces every stream setup error to code 2.
                eprintln!("portal_stream_start_failed error={error:#}");
                (StreamResult::Failed, None)
            }
        };
        if parent_lease.is_none() {
            cleanup.submit(
                &policy,
                PolicyCall::CloseSession {
                    session_handle: session,
                },
                origin_pid,
            );
        }
        let delivered = answers.send(WorkerAnswer {
            request,
            outcome: WorkerOutcome::Stream(outcome),
            _worker: worker,
        });
        // A successful send moves the graph into the portal service. A failed
        // send returns and drops it here. In either case, drop the send result
        // before waiting so the graph's release guard can wake this thread.
        drop(delivered);
        if let Some(parent_lease) = parent_lease {
            parent_lease.wait();
        }
    });
}

fn spawn_screenshot_worker(context: WorkerContext, interactive: bool, target: u32) {
    let WorkerContext {
        policy,
        answers,
        request,
        origin_pid,
        cancelled,
        worker,
        cleanup,
    } = context;
    thread::spawn(move || {
        let work = || -> std::result::Result<WrittenScreenshot, WorkFailure> {
            if cancelled.load(Ordering::Acquire) {
                return Err(WorkFailure::Refused(Refusal::Cancelled));
            }
            let approval = policy_call_cancellable(
                &policy,
                &PolicyCall::Screenshot {
                    request_handle: request.clone(),
                    interactive,
                    target,
                },
                origin_pid,
                portal::PORTAL_POLICY_TIMEOUT,
                &cancelled,
            )
            .map_err(|error| {
                if cancelled.load(Ordering::Acquire) {
                    WorkFailure::Refused(Refusal::Cancelled)
                } else {
                    WorkFailure::Failed(error)
                }
            })?;
            let capture = match approval {
                PolicyReply::ScreenshotApproved { capture, .. } => capture,
                PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                _ => {
                    return Err(WorkFailure::Failed(anyhow!(
                        "the screenshot request returned an unexpected policy outcome"
                    )))
                }
            };
            if cancelled.load(Ordering::Acquire) {
                return Err(WorkFailure::Refused(Refusal::Cancelled));
            }
            let (destination, uri, path) =
                portal::create_screenshot_destination().map_err(WorkFailure::Failed)?;
            let written = policy_call(
                &policy,
                &PolicyCall::WriteScreenshot {
                    request_handle: request.clone(),
                    capture,
                },
                Some(&destination),
                origin_pid,
            );
            finish_screenshot_write(written, &destination, uri, path, &cancelled)
        };
        let outcome = match work() {
            Ok(written) => ScreenshotResult::Written(written),
            Err(WorkFailure::Refused(reason)) => ScreenshotResult::Refused(reason),
            Err(WorkFailure::Failed(error)) => {
                drop(error);
                ScreenshotResult::Failed
            }
        };
        if cancelled.load(Ordering::Acquire) {
            cleanup.submit(
                &policy,
                PolicyCall::CancelRequest {
                    request_handle: request.clone(),
                },
                origin_pid,
            );
        }
        let _ = answers.send(WorkerAnswer {
            request,
            outcome: WorkerOutcome::Screenshot(outcome),
            _worker: worker,
        });
    });
}

/// Every unsuccessful write retires its private destination, including a lost
/// or undecodable reply after the broker wrote only part of the image.
fn finish_screenshot_write(
    written: Result<PolicyReply>,
    destination: &OwnedFd,
    uri: String,
    path: PathBuf,
    cancelled: &AtomicBool,
) -> std::result::Result<WrittenScreenshot, WorkFailure> {
    let outcome = match written {
        Ok(PolicyReply::ScreenshotWritten { .. })
            if !cancelled.load(Ordering::Acquire)
                && portal::screenshot_path_matches(&path, destination) =>
        {
            Ok(WrittenScreenshot {
                uri,
                path: Some(path.clone()),
            })
        }
        Ok(PolicyReply::Refused { reason }) => Err(WorkFailure::Refused(reason)),
        _ if cancelled.load(Ordering::Acquire) => Err(WorkFailure::Refused(Refusal::Cancelled)),
        Err(error) => Err(WorkFailure::Failed(error)),
        Ok(_) => Err(WorkFailure::Failed(anyhow!(
            "the approved screenshot was not written"
        ))),
    };
    if outcome.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    outcome
}

fn spawn_file_chooser_worker(
    context: WorkerContext,
    documents: Option<DocumentEndpoint>,
    access: CallerAccess,
    mut chooser_request: portal::FileChooserRequest,
    owner: String,
) {
    let WorkerContext {
        policy,
        answers,
        request,
        origin_pid,
        cancelled,
        worker,
        cleanup,
    } = context;
    thread::spawn(move || {
        let mut work = || -> std::result::Result<PreparedFileSelection, WorkFailure> {
            portal_documents::resolve_request_paths(
                documents.as_ref(),
                &access,
                &mut chooser_request,
            )
            .context("resolve file chooser suggestions")
            .map_err(WorkFailure::Failed)?;
            // Retain this one identity across every resumed selection. Only
            // its exact answer may request a writable document grant.
            let open_access = portal_documents::open_access::OpenAccessChoice::insert(
                &mut chooser_request,
                "Access",
                "Read-only",
                "Editable",
            );
            if cancelled.load(Ordering::Acquire) {
                return Err(WorkFailure::Refused(Refusal::Cancelled));
            }
            let paged = matches!(
                policy_call(
                    &policy,
                    &PolicyCall::FileChooserCapabilities,
                    None,
                    origin_pid
                ),
                Ok(PolicyReply::FileChooserCapabilities {
                    paged_selection: true
                })
            );
            let mut ask = if paged {
                PolicyCall::ChooseFilesPaged {
                    request_handle: request.clone(),
                    request: Box::new(chooser_request.clone()),
                }
            } else {
                PolicyCall::ChooseFiles {
                    request_handle: request.clone(),
                    request: Box::new(chooser_request.clone()),
                }
            };
            loop {
                let reply = policy_call_cancellable(
                    &policy,
                    &ask,
                    origin_pid,
                    portal::FILE_CHOOSER_POLICY_TIMEOUT,
                    &cancelled,
                )
                .context(portal_documents::Step::Ask)
                .map_err(|error| {
                    if cancelled.load(Ordering::Acquire) {
                        WorkFailure::Refused(Refusal::Cancelled)
                    } else {
                        WorkFailure::Failed(error)
                    }
                })?;
                let (mut selection, transfer) = match reply {
                    PolicyReply::FilesChosen { selection } => (selection, None),
                    PolicyReply::FileSelectionReady {
                        transfer,
                        selection,
                    } if paged => {
                        let pulled =
                            pull_selection(selection, &transfer, &cancelled, |page, offset| {
                                policy_call_cancellable(
                                    &policy,
                                    &PolicyCall::PullFileSelection {
                                        request_handle: request.clone(),
                                        transfer: transfer.clone(),
                                        page,
                                        offset,
                                    },
                                    origin_pid,
                                    portal::PORTAL_POLICY_TIMEOUT,
                                    &cancelled,
                                )
                            });
                        let selection = match pulled {
                            Ok(selection) => selection,
                            Err(WorkFailure::Refused(reason)) => {
                                return Err(WorkFailure::Refused(reason))
                            }
                            Err(WorkFailure::Failed(error)) => {
                                drop(error);
                                if cancelled.load(Ordering::Acquire) {
                                    return Err(WorkFailure::Refused(Refusal::Cancelled));
                                }
                                match policy_call(
                                    &policy,
                                    &PolicyCall::FailFileSelection {
                                        request_handle: request.clone(),
                                        transfer,
                                        reason: Refusal::Transport,
                                    },
                                    None,
                                    origin_pid,
                                )
                                .map_err(WorkFailure::Failed)?
                                {
                                    PolicyReply::Accepted => {
                                        ask = PolicyCall::ResumeFileChooser {
                                            request_handle: request.clone(),
                                        };
                                        continue;
                                    }
                                    PolicyReply::Refused { reason } => {
                                        return Err(WorkFailure::Refused(reason))
                                    }
                                    _ => {
                                        return Err(WorkFailure::Failed(anyhow!(
                                            "unexpected transfer failure acknowledgement"
                                        )))
                                    }
                                }
                            }
                        };
                        (selection, Some(transfer))
                    }
                    PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                    _ => {
                        return Err(WorkFailure::Failed(
                            anyhow!("unexpected file selection outcome")
                                .context(portal_documents::Step::Unexpected),
                        ))
                    }
                };
                if cancelled.load(Ordering::Acquire) {
                    return Err(WorkFailure::Refused(Refusal::Cancelled));
                }
                let prepared = portal_documents::open_access::prepare_selection_with_choice(
                    documents.as_ref(),
                    &access,
                    &chooser_request,
                    open_access.as_ref(),
                    &mut selection,
                )
                .context("mediate the approved file chooser selection");
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(error) if transfer.is_some() => {
                        drop(error);
                        match policy_call(
                            &policy,
                            &PolicyCall::FailFileSelection {
                                request_handle: request.clone(),
                                transfer: transfer.clone().expect("paged transfer"),
                                reason: Refusal::InvalidArgument,
                            },
                            None,
                            origin_pid,
                        )
                        .map_err(WorkFailure::Failed)?
                        {
                            PolicyReply::Accepted => {
                                ask = PolicyCall::ResumeFileChooser {
                                    request_handle: request.clone(),
                                };
                                continue;
                            }
                            PolicyReply::Refused { reason } => {
                                return Err(WorkFailure::Refused(reason))
                            }
                            _ => {
                                return Err(WorkFailure::Failed(anyhow!(
                                    "unexpected preparation failure acknowledgement"
                                )))
                            }
                        }
                    }
                    Err(error) => return Err(WorkFailure::Failed(error)),
                };
                if cancelled.load(Ordering::Acquire) {
                    return Err(WorkFailure::Refused(Refusal::Cancelled));
                }
                // Encode the exact public URI/choice/filter result before the
                // final revalidation retires consent. Its only content limit
                // is the D-Bus protocol's maximum complete message length.
                let public = file_selection_response(
                    &request,
                    &owner,
                    &prepared.uris,
                    &selection.choices,
                    selection.current_filter.as_ref(),
                );
                if public.encode(1).is_err() {
                    drop(prepared);
                    if let Some(transfer) = &transfer {
                        match policy_call(
                            &policy,
                            &PolicyCall::FailFileSelection {
                                request_handle: request.clone(),
                                transfer: transfer.clone(),
                                reason: Refusal::Limit,
                            },
                            None,
                            origin_pid,
                        )
                        .map_err(WorkFailure::Failed)?
                        {
                            PolicyReply::Accepted => {
                                ask = PolicyCall::ResumeFileChooser {
                                    request_handle: request.clone(),
                                };
                                continue;
                            }
                            PolicyReply::Refused { reason } => {
                                return Err(WorkFailure::Refused(reason))
                            }
                            _ => {
                                return Err(WorkFailure::Failed(anyhow!(
                                    "unexpected encoding failure acknowledgement"
                                )))
                            }
                        }
                    }
                    return Err(WorkFailure::Refused(Refusal::Limit));
                }
                let complete = match transfer {
                    Some(transfer) => PolicyCall::CompleteFileSelection {
                        request_handle: request.clone(),
                        transfer,
                    },
                    None => PolicyCall::CompleteFileChooser {
                        request_handle: request.clone(),
                    },
                };
                match policy_call(&policy, &complete, None, origin_pid)
                    .context(portal_documents::Step::Complete)
                    .map_err(WorkFailure::Failed)?
                {
                    PolicyReply::Accepted => {}
                    PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                    _ => {
                        return Err(WorkFailure::Failed(anyhow!(
                            "unexpected selection completion outcome"
                        )))
                    }
                }
                if cancelled.load(Ordering::Acquire) {
                    return Err(WorkFailure::Refused(Refusal::Cancelled));
                }
                return Ok(PreparedFileSelection {
                    documents: prepared,
                    choices: selection.choices,
                    current_filter: selection.current_filter,
                });
            }
        };
        let outcome = match work() {
            Ok(selection) => FileChooserResult::Chosen(Box::new(selection)),
            Err(WorkFailure::Refused(reason)) => FileChooserResult::Refused(reason),
            Err(WorkFailure::Failed(error)) => {
                // Log only `failed_step` (never the error chain) because the chain can arise from a
                // user-selected path and future context must not leak it.
                let step = portal_documents::failed_step(&error);
                drop(error);
                eprintln!("file_chooser_worker_failed step={step}");
                FileChooserResult::Failed
            }
        };
        if cancelled.load(Ordering::Acquire) || !matches!(&outcome, FileChooserResult::Chosen(_)) {
            cleanup.submit(
                &policy,
                PolicyCall::CancelRequest {
                    request_handle: request.clone(),
                },
                origin_pid,
            );
        }
        let _ = answers.send(WorkerAnswer {
            request,
            outcome: WorkerOutcome::FileChooser(outcome),
            _worker: worker,
        });
    });
}

fn pull_selection(
    mut selection: portal::FileChooserSelection,
    transfer: &str,
    cancelled: &AtomicBool,
    mut pull: impl FnMut(usize, usize) -> Result<PolicyReply>,
) -> std::result::Result<portal::FileChooserSelection, WorkFailure> {
    if !selection.paths.is_empty() || !selection.overwrite_approved.is_empty() {
        return Err(WorkFailure::Failed(anyhow!(
            "paged metadata included unpaged paths"
        )));
    }
    let (mut page, mut offset) = (0, 0);
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(WorkFailure::Refused(Refusal::Cancelled));
        }
        match pull(page, offset).map_err(WorkFailure::Failed)? {
            PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
            PolicyReply::FileSelectionPage {
                transfer: id,
                page: returned_page,
                offset: returned_offset,
                next_page,
                next_offset,
                paths,
                replacing,
                done,
            } if id == transfer
                && (returned_page, returned_offset) == (page, offset)
                && (next_page, next_offset) > (page, offset)
                && (!paths.is_empty() || !replacing.is_empty()) =>
            {
                selection.paths.extend(paths);
                selection.overwrite_approved.extend(replacing);
                if done {
                    return Ok(selection);
                }
                page = next_page;
                offset = next_offset;
            }
            _ => {
                return Err(WorkFailure::Failed(anyhow!(
                    "the selection page was missing, reordered or belonged to another transfer"
                )))
            }
        }
    }
}
fn file_selection_response(
    request: &str,
    owner: &str,
    uris: &[String],
    choices: &[(String, String)],
    filter: Option<&portal::FileChooserFilter>,
) -> Message {
    let mut entries = vec![("uris", Value::strings(uris.iter().cloned()))];
    if !choices.is_empty() {
        entries.push(("choices", file_chooser_choices_value(choices)));
    }
    if let Some(filter) = filter {
        entries.push(("current_filter", file_chooser_filter_value(filter)));
    }
    response_signal(request, owner, RESPONSE_SUCCESS, dictionary(entries))
}

fn response_for_policy(outcome: Result<PolicyReply, String>) -> (u32, Value) {
    match outcome {
        Ok(PolicyReply::Accepted) => (RESPONSE_SUCCESS, empty_dictionary()),
        Ok(PolicyReply::Refused {
            reason: Refusal::Cancelled | Refusal::Locked,
        }) => (RESPONSE_CANCELLED, empty_dictionary()),
        _ => (RESPONSE_OTHER, empty_dictionary()),
    }
}

fn file_chooser_filter_value(filter: &portal::FileChooserFilter) -> Value {
    Value::Struct(vec![
        Value::Str(filter.label.clone()),
        Value::Array {
            element: "(us)".to_owned(),
            items: filter
                .rules
                .iter()
                .map(|rule| {
                    Value::Struct(vec![
                        Value::Uint32(rule.kind),
                        Value::Str(rule.pattern.clone()),
                    ])
                })
                .collect(),
        },
    ])
}

fn file_chooser_choices_value(choices: &[(String, String)]) -> Value {
    Value::Array {
        element: "(ss)".to_owned(),
        items: choices
            .iter()
            .map(|(id, selected)| {
                Value::Struct(vec![Value::Str(id.clone()), Value::Str(selected.clone())])
            })
            .collect(),
    }
}

fn response_signal(path: &str, owner: &str, code: u32, results: Value) -> Message {
    let mut signal = Message::signal(path, REQUEST_INTERFACE, "Response")
        .with_body(vec![Value::Uint32(code), results]);
    signal.destination = Some(owner.to_owned());
    signal
}

fn closed_signal(path: &str, owner: &str) -> Message {
    let mut signal =
        Message::signal(path, SESSION_INTERFACE, "Closed").with_body(vec![empty_dictionary()]);
    signal.destination = Some(owner.to_owned());
    signal
}

fn session_properties(call: &Message) -> Message {
    if !((call.is(PROPERTIES_INTERFACE, "Get") && has_signature(call, "ss"))
        || (call.is(PROPERTIES_INTERFACE, "GetAll") && has_signature(call, "s")))
    {
        return Message::error_to(
            call,
            DBUS_INVALID_ARGS,
            "Session properties have an invalid signature",
        );
    }
    if call.body[0].as_str() != Some(SESSION_INTERFACE) {
        return Message::error_to(
            call,
            UNKNOWN_INTERFACE,
            "the session object does not serve that interface",
        );
    }
    answer_static_properties(
        call,
        &[("version", Value::Uint32(SESSION_VERSION))],
        &StaticProperties::simple(
            "the session has no such property",
            DBUS_INVALID_ARGS,
            "Session properties have an invalid signature",
        ),
    )
}

fn source_type(source: &DesktopCaptureSource) -> u32 {
    match source {
        DesktopCaptureSource::Monitor { .. } | DesktopCaptureSource::DesktopRegion { .. } => {
            portal::SOURCE_MONITOR
        }
        DesktopCaptureSource::Window { .. } => portal::SOURCE_WINDOW,
    }
}

fn stream_response(sources: &[DesktopCaptureSource], nodes: &[portal::PipeWireNode]) -> Value {
    // Both lists are built in the same approval order, and finish publishes
    // exactly one negotiated node for each installed producer.
    debug_assert_eq!(sources.len(), nodes.len());
    Value::Array {
        element: "(ua{sv})".to_owned(),
        items: sources
            .iter()
            .zip(nodes)
            .map(|(source, node)| {
                Value::Struct(vec![
                    Value::Uint32(node.id),
                    dictionary(stream_properties(source, *node)),
                ])
            })
            .collect(),
    }
}

/// PipeWire node caps use device pixels, whereas portal stream size/position use compositor-logical
/// coordinates.
fn stream_properties(
    source: &DesktopCaptureSource,
    node: portal::PipeWireNode,
) -> Vec<(&'static str, Value)> {
    let logical = source.region();
    let mut properties = vec![
        ("mapping_id", Value::Str(eis::mapping_id(logical))),
        (
            "size",
            Value::Struct(vec![
                Value::Int32(logical.width),
                Value::Int32(logical.height),
            ]),
        ),
        ("source_type", Value::Uint32(source_type(source))),
        ("pipewire-serial", Value::Uint64(node.serial)),
    ];
    if matches!(source, DesktopCaptureSource::Monitor { .. }) {
        properties.push((
            "position",
            Value::Struct(vec![Value::Int32(logical.x), Value::Int32(logical.y)]),
        ));
    }
    properties
}

fn portal_properties(call: &Message) -> Message {
    if !((call.is(PROPERTIES_INTERFACE, "Get") && has_signature(call, "ss"))
        || (call.is(PROPERTIES_INTERFACE, "GetAll") && has_signature(call, "s")))
    {
        return Message::error_to(
            call,
            DBUS_INVALID_ARGS,
            "portal properties have an invalid signature",
        );
    }
    let interface = call
        .body
        .first()
        .and_then(Value::as_str)
        .unwrap_or_default();
    let properties: &[(&str, Value)] = match interface {
        REMOTE_INTERFACE => &[
            ("version", Value::Uint32(2)),
            ("AvailableDeviceTypes", Value::Uint32(3)),
        ],
        SCREENCAST_INTERFACE => &[
            ("version", Value::Uint32(portal::SCREENCAST_VERSION)),
            (
                "AvailableSourceTypes",
                Value::Uint32(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW),
            ),
            (
                "AvailableCursorModes",
                Value::Uint32(portal::CURSOR_HIDDEN | portal::CURSOR_EMBEDDED),
            ),
        ],
        SCREENSHOT_INTERFACE => &[("version", Value::Uint32(portal::SCREENSHOT_VERSION))],
        FILE_CHOOSER_INTERFACE => &[("version", Value::Uint32(portal::FILE_CHOOSER_VERSION))],
        wallpaper::INTERFACE => &[(
            "version",
            Value::Uint32(crate::portal_documents::wallpaper::VERSION),
        )],
        PRINT_INTERFACE => &[("version", Value::Uint32(portal::PRINT_VERSION))],
        trash::INTERFACE => &[("version", Value::Uint32(trash::VERSION))],
        _ => {
            return Message::error_to(
                call,
                UNKNOWN_INTERFACE,
                "the portal does not serve that interface",
            )
        }
    };
    answer_static_properties(
        call,
        properties,
        &StaticProperties::simple(
            "the portal has no such property",
            DBUS_INVALID_ARGS,
            "portal properties have an invalid signature",
        ),
    )
}

fn exact_dictionary(value: Option<&Value>) -> Option<&Value> {
    match value? {
        Value::Array { element, items } if element == "{sv}" => {
            let mut names = BTreeSet::new();
            for item in items {
                let Value::DictEntry(key, entry_value) = item else {
                    return None;
                };
                let Value::Str(key) = key.as_ref() else {
                    return None;
                };
                if !matches!(entry_value.as_ref(), Value::Variant(_)) || !names.insert(key.as_str())
                {
                    return None;
                }
            }
            value
        }
        _ => None,
    }
}

fn object_path(value: &Value) -> Option<&str> {
    match value {
        Value::ObjectPath(path) => Some(path),
        _ => None,
    }
}

fn parse_file_chooser_call(
    call: &Message,
) -> std::result::Result<(String, portal::FileChooserRequest), String> {
    let kind = match call.member.as_deref() {
        Some("OpenFile") => portal::FileChooserKind::OpenFile {
            multiple: false,
            directory: false,
        },
        Some("SaveFile") => portal::FileChooserKind::SaveFile,
        Some("SaveFiles") => portal::FileChooserKind::SaveFiles { files: Vec::new() },
        _ => return Err("the FileChooser method is not implemented".to_owned()),
    };
    if !has_signature(call, "ssa{sv}") {
        return Err(format!(
            "{} requires a parent-window string, title, and option dictionary",
            call.member.as_deref().unwrap_or("FileChooser")
        ));
    }
    let parent_window = call.body[0]
        .as_str()
        .filter(|value| {
            bounded_file_chooser_text(value, true)
                && value.len() <= seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
        })
        .ok_or_else(|| "parent_window is not a bounded string".to_owned())?
        .to_owned();
    let title = call.body[1]
        .as_str()
        .filter(|value| bounded_file_chooser_text(value, true))
        .ok_or_else(|| "title is not a bounded string".to_owned())?
        .to_owned();
    let options = exact_dictionary(call.body.get(2))
        .ok_or_else(|| "FileChooser requires an option dictionary".to_owned())?;
    if options
        .as_array()
        .is_none_or(|items| items.len() > portal::MAX_FILE_CHOOSER_OPTIONS)
    {
        return Err("FileChooser has too many options".to_owned());
    }
    let request_token = option_token(options, "handle_token")
        .map_err(|()| "handle_token is not a valid handle token".to_owned())?;
    let accept_label = option_string(options, "accept_label", false)?;
    let modal =
        option_bool(options, "modal", true).map_err(|()| "modal must be a boolean".to_owned())?;
    let choices = option_file_chooser_choices(options)?;
    let current_folder = option_nul_path(options, "current_folder")?;

    let (kind, filters, current_filter, current_file, current_name) = match kind {
        portal::FileChooserKind::OpenFile { .. } => {
            let multiple = option_bool(options, "multiple", false)
                .map_err(|()| "multiple must be a boolean".to_owned())?;
            let directory = option_bool(options, "directory", false)
                .map_err(|()| "directory must be a boolean".to_owned())?;
            let filters = option_file_chooser_filters(options)?;
            let current_filter = option_file_chooser_filter(options, "current_filter")?;
            validate_current_filter(&filters, current_filter.as_ref())?;
            (
                portal::FileChooserKind::OpenFile {
                    multiple,
                    directory,
                },
                filters,
                current_filter,
                None,
                None,
            )
        }
        portal::FileChooserKind::SaveFile => {
            let filters = option_file_chooser_filters(options)?;
            let current_filter = option_file_chooser_filter(options, "current_filter")?;
            validate_current_filter(&filters, current_filter.as_ref())?;
            (
                portal::FileChooserKind::SaveFile,
                filters,
                current_filter,
                option_nul_path(options, "current_file")?,
                option_string(options, "current_name", true)?,
            )
        }
        portal::FileChooserKind::SaveFiles { .. } => {
            let files = option_save_file_names(options)?;
            (
                portal::FileChooserKind::SaveFiles { files },
                Vec::new(),
                None,
                None,
                None,
            )
        }
    };
    Ok((
        request_token,
        portal::FileChooserRequest {
            parent_window,
            title,
            accept_label,
            modal,
            kind,
            filters,
            current_filter,
            choices,
            current_folder,
            current_file,
            current_name,
        },
    ))
}

fn bounded_file_chooser_text(value: &str, may_be_empty: bool) -> bool {
    (may_be_empty || !value.is_empty())
        && value.len() <= portal::MAX_FILE_CHOOSER_TEXT_BYTES
        && !value.chars().any(char::is_control)
}

fn option_string(
    options: &Value,
    key: &str,
    may_be_empty: bool,
) -> std::result::Result<Option<String>, String> {
    match options.entry(key) {
        None => Ok(None),
        Some(Value::Str(value)) if bounded_file_chooser_text(value, may_be_empty) => {
            Ok(Some(value.clone()))
        }
        Some(_) => Err(format!("{key} must be a bounded string")),
    }
}

fn option_nul_path(options: &Value, key: &str) -> std::result::Result<Option<Vec<u8>>, String> {
    let Some(value) = options.entry(key) else {
        return Ok(None);
    };
    let bytes = exact_byte_array(value).ok_or_else(|| format!("{key} must be a byte array"))?;
    let path = bytes
        .strip_suffix(&[0])
        .filter(|path| {
            !path.is_empty()
                && path.len() <= portal::MAX_FILE_CHOOSER_PATH_BYTES
                && path[0] == b'/'
                && !path.contains(&0)
        })
        .ok_or_else(|| format!("{key} must be an absolute NUL-terminated filesystem path"))?;
    Ok(Some(path.to_vec()))
}

fn exact_byte_array(value: &Value) -> Option<Vec<u8>> {
    if let Value::Bytes(bytes) = value {
        return Some(bytes.clone());
    }
    let Value::Array { element, items } = value else {
        return None;
    };
    if element != "y" {
        return None;
    }
    items
        .iter()
        .map(|item| match item {
            Value::Byte(byte) => Some(*byte),
            _ => None,
        })
        .collect()
}

fn option_file_chooser_filters(
    options: &Value,
) -> std::result::Result<Vec<portal::FileChooserFilter>, String> {
    let Some(value) = options.entry("filters") else {
        return Ok(Vec::new());
    };
    let Value::Array { element, items } = value else {
        return Err("filters must be an array of file filters".to_owned());
    };
    if element != "(sa(us))" || items.len() > portal::MAX_FILE_CHOOSER_FILTERS {
        return Err("filters has an invalid type or too many entries".to_owned());
    }
    items.iter().map(parse_file_chooser_filter).collect()
}

fn option_file_chooser_filter(
    options: &Value,
    key: &str,
) -> std::result::Result<Option<portal::FileChooserFilter>, String> {
    options
        .entry(key)
        .map(parse_file_chooser_filter)
        .transpose()
}

fn parse_file_chooser_filter(
    value: &Value,
) -> std::result::Result<portal::FileChooserFilter, String> {
    let Value::Struct(fields) = value else {
        return Err("a file filter has the wrong type".to_owned());
    };
    let [Value::Str(label), Value::Array { element, items }] = fields.as_slice() else {
        return Err("a file filter has the wrong fields".to_owned());
    };
    if !bounded_file_chooser_text(label, false)
        || element != "(us)"
        || items.is_empty()
        || items.len() > portal::MAX_FILE_CHOOSER_FILTER_RULES
    {
        return Err("a file filter is empty or exceeds the chooser limits".to_owned());
    }
    let rules = items
        .iter()
        .map(|item| {
            let Value::Struct(fields) = item else {
                return Err("a file filter rule has the wrong type".to_owned());
            };
            let [Value::Uint32(kind), Value::Str(pattern)] = fields.as_slice() else {
                return Err("a file filter rule has the wrong fields".to_owned());
            };
            if !matches!(kind, 0 | 1) || !bounded_file_chooser_text(pattern, false) {
                return Err("a file filter rule is not supported".to_owned());
            }
            if *kind == 1 && !seeddesk_ui::file_chooser::valid_mime_type_pattern(pattern) {
                return Err("a MIME filter is not valid".to_owned());
            }
            Ok(portal::FileChooserFilterRule {
                kind: *kind,
                pattern: pattern.clone(),
            })
        })
        .collect::<std::result::Result<Vec<_>, String>>()?;
    Ok(portal::FileChooserFilter {
        label: label.clone(),
        rules,
    })
}

fn validate_current_filter(
    filters: &[portal::FileChooserFilter],
    current: Option<&portal::FileChooserFilter>,
) -> std::result::Result<(), String> {
    // FileChooser v4 allows a standalone current_filter when filters is empty.
    if !filters.is_empty() && current.is_some_and(|current| !filters.contains(current)) {
        Err("current_filter does not match any offered filter".to_owned())
    } else {
        Ok(())
    }
}

fn option_file_chooser_choices(
    options: &Value,
) -> std::result::Result<Vec<portal::FileChooserChoice>, String> {
    let Some(value) = options.entry("choices") else {
        return Ok(Vec::new());
    };
    let Value::Array { element, items } = value else {
        return Err("choices must be an array of chooser choices".to_owned());
    };
    if element != "(ssa(ss)s)" || items.len() > portal::MAX_FILE_CHOOSER_CHOICES {
        return Err("choices has an invalid type or too many entries".to_owned());
    }
    let mut choice_ids = BTreeSet::new();
    items
        .iter()
        .map(|item| {
            let Value::Struct(fields) = item else {
                return Err("a chooser choice has the wrong type".to_owned());
            };
            let [Value::Str(id), Value::Str(label), Value::Array { element, items }, Value::Str(selected)] =
                fields.as_slice()
            else {
                return Err("a chooser choice has the wrong fields".to_owned());
            };
            if !bounded_file_chooser_text(id, false)
                || !bounded_file_chooser_text(label, false)
                || !choice_ids.insert(id.as_str())
                || element != "(ss)"
                || items.len() > portal::MAX_FILE_CHOOSER_CHOICE_OPTIONS
            {
                return Err("a chooser choice is invalid or repeated".to_owned());
            }
            let mut option_ids = BTreeSet::new();
            let parsed = items
                .iter()
                .map(|item| {
                    let Value::Struct(fields) = item else {
                        return Err("a chooser choice option has the wrong type".to_owned());
                    };
                    let [Value::Str(id), Value::Str(label)] = fields.as_slice() else {
                        return Err("a chooser choice option has the wrong fields".to_owned());
                    };
                    if !bounded_file_chooser_text(id, false)
                        || !bounded_file_chooser_text(label, false)
                        || !option_ids.insert(id.as_str())
                    {
                        return Err("a chooser choice option is invalid or repeated".to_owned());
                    }
                    Ok((id.clone(), label.clone()))
                })
                .collect::<std::result::Result<Vec<_>, String>>()?;
            let selected = if parsed.is_empty() {
                match selected.as_str() {
                    "" | "false" => "false".to_owned(),
                    "true" => "true".to_owned(),
                    _ => return Err("a boolean chooser choice has an invalid value".to_owned()),
                }
            } else if selected.is_empty() {
                parsed[0].0.clone()
            } else if parsed.iter().any(|(id, _)| id == selected) {
                selected.clone()
            } else {
                return Err("a chooser choice selects an unknown option".to_owned());
            };
            Ok(portal::FileChooserChoice {
                id: id.clone(),
                label: label.clone(),
                options: parsed,
                selected,
            })
        })
        .collect()
}

fn option_save_file_names(options: &Value) -> std::result::Result<Vec<Vec<u8>>, String> {
    let Some(value) = options.entry("files") else {
        return Err("SaveFiles requires the files option".to_owned());
    };
    let Value::Array { element, items } = value else {
        return Err("files must be an array of byte arrays".to_owned());
    };
    if element != "ay" || items.is_empty() || items.len() > portal::MAX_SAVE_FILE_NAMES {
        return Err("files is empty or exceeds the chooser limit".to_owned());
    }
    items
        .iter()
        .map(|item| {
            let bytes = exact_byte_array(item)
                .ok_or_else(|| "a SaveFiles name is not a byte array".to_owned())?;
            let name = bytes
                .strip_suffix(&[0])
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 255
                        && !name.contains(&0)
                        && !name.contains(&b'/')
                        && *name != b"."
                        && *name != b".."
                })
                .ok_or_else(|| "a SaveFiles name is not a NUL-terminated file name".to_owned())?;
            Ok(name.to_vec())
        })
        .collect()
}

fn option_token(options: &Value, key: &str) -> std::result::Result<String, ()> {
    let token = match options.entry(key) {
        Some(Value::Str(token)) => token.clone(),
        Some(_) => return Err(()),
        None => format!("seeddesk_{}", uuid::Uuid::new_v4().simple()),
    };
    valid_token(&token).then_some(token).ok_or(())
}

fn option_u32(options: &Value, key: &str, default: u32) -> std::result::Result<u32, ()> {
    let Some(value) = options.entry(key) else {
        return Ok(default);
    };
    match value {
        Value::Uint32(value) => Ok(*value),
        _ => Err(()),
    }
}

fn option_bool(options: &Value, key: &str, default: bool) -> std::result::Result<bool, ()> {
    let Some(value) = options.entry(key) else {
        return Ok(default);
    };
    match value {
        Value::Bool(value) => Ok(*value),
        _ => Err(()),
    }
}

fn valid_token(token: &str) -> bool {
    dbus_endpoint::valid_handle_token(token, portal::MAX_PORTAL_HANDLE_BYTES)
}

fn invalid(call: &Message, message: &str) -> Message {
    Message::error_to(call, INVALID_ARGUMENT, message)
}

fn not_allowed(call: &Message, message: &str) -> Message {
    Message::error_to(call, NOT_ALLOWED, message)
}

fn unknown_method(call: &Message) -> Message {
    Message::error_to(
        call,
        "org.freedesktop.DBus.Error.UnknownMethod",
        "the desktop portal does not implement this method",
    )
}

const REQUEST_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.portal.Request\">\n\
\x20   <method name=\"Close\"/>\n\
\x20   <signal name=\"Response\">\n\
\x20     <arg type=\"u\" name=\"response\"/>\n\
\x20     <arg type=\"a{sv}\" name=\"results\"/>\n\
\x20   </signal>\n\
\x20 </interface>\n\
</node>\n";

const SESSION_INTROSPECTION: &str = "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n\
<node>\n\
\x20 <interface name=\"org.freedesktop.portal.Session\">\n\
\x20   <property name=\"version\" type=\"u\" access=\"read\"/>\n\
\x20   <method name=\"Close\"/>\n\
\x20   <signal name=\"Closed\">\n\
\x20     <arg type=\"a{sv}\" name=\"details\"/>\n\
\x20   </signal>\n\
\x20 </interface>\n\
</node>\n";

/// Per-process desktop service listener for tests that refuses every query, preventing test portals
/// from raising consent pickers and grabbing the keyboard on the user's live desktop socket.
#[cfg(any(test, feature = "test-support"))]
pub mod test_service {
    use super::*;
    use std::sync::OnceLock;

    static ENDPOINT: OnceLock<PolicyEndpoint> = OnceLock::new();

    pub fn endpoint() -> PolicyEndpoint {
        ENDPOINT.get_or_init(start).clone()
    }

    pub fn endpoint_for(purpose: &str) -> PolicyEndpoint {
        // Abstract, so a suite that ends abruptly still leaves nothing behind.
        // PIDs repeat across sandboxes sharing a network namespace; give each
        // listener its own identity. The test prefix cannot name a live session.
        PolicyEndpoint::at(PathBuf::from(format!(
            "@seeddesk-desktop-service-test-{purpose}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple(),
        )))
    }

    pub fn start() -> PolicyEndpoint {
        let endpoint = endpoint_for("policy");
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let listener = desktop_service::bind_listener(endpoint.path(), uid)
            .expect("bind a desktop service of this test process's own");
        thread::spawn(move || loop {
            let Ok(incoming) = desktop_service::accept_call(&listener, uid) else {
                // One caller that sent nothing must not end the service for
                // the rest of the suite, and a listener that has begun failing
                // outright must not spin.
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt a refused accept, out of descriptors, announces nothing when the next
                // would succeed
                thread::sleep(Duration::from_millis(10));
                continue;
            };
            let refusal = portal::encode_policy_reply(PolicyReply::Refused {
                reason: Refusal::Unsupported,
            })
            .expect("encode the one answer this service gives");
            let _ = desktop_service::answer_call(&incoming.connection, &refusal);
        });
        endpoint
    }
}

#[cfg(test)]
pub(crate) mod contract_test_support;

#[cfg(test)]
mod tests {
    use super::contract_test_support::{
        assert_error_reply, assert_introspection, assert_properties_contract,
        assert_rejected_calls, close_call, ForeignInterface, PropertiesContract,
    };
    use super::*;
    use crate::dbus::MessageKind;
    use std::os::unix::ffi::OsStrExt;

    const OWNER: &str = ":1.20";
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_20/session";

    #[derive(Default, Debug)]
    struct GraphTrace {
        events: Vec<(&'static str, u64)>,
        live: BTreeSet<u64>,
    }

    #[derive(Debug)]
    struct TestGraph {
        trace: std::rc::Rc<std::cell::RefCell<GraphTrace>>,
        fail_add: bool,
        fail_finish: bool,
        cancel_finish: bool,
    }

    impl CaptureGraph for TestGraph {
        type Ready = Self;
        type Lease = ();

        fn add(&mut self, approval: &CaptureApproval, width: u32, height: u32) -> Result<OwnedFd> {
            let expected = capture_device_size(approval.source.region(), approval.scale_percent);
            assert_eq!((width, height), (expected.0 as u32, expected.1 as u32));
            let mut trace = self.trace.borrow_mut();
            trace.events.push(("add", approval.capture));
            if self.fail_add && !trace.live.is_empty() {
                return Err(anyhow!("injected producer failure"));
            }
            trace.live.insert(approval.capture);
            Ok(std::fs::File::open("/dev/null")?.into())
        }

        fn finish(self, cancelled: &AtomicBool) -> Result<(Self::Ready, Self::Lease)> {
            self.trace.borrow_mut().events.push(("finish", 0));
            if self.fail_finish {
                return Err(anyhow!("injected negotiation failure"));
            }
            if self.cancel_finish {
                cancelled.store(true, Ordering::Release);
            }
            Ok((self, ()))
        }
    }

    impl Drop for TestGraph {
        fn drop(&mut self) {
            self.trace.borrow_mut().live.clear();
        }
    }

    fn approved_sources() -> Vec<CaptureApproval> {
        use seeddesk_core::{desktop_protocol::DesktopCaptureCursorMode, model::Rect};
        let region = Rect {
            x: 10,
            y: 20,
            width: 4,
            height: 2,
        };
        vec![
            CaptureApproval {
                capture: 91,
                source: DesktopCaptureSource::Monitor {
                    display: "approved-display".to_owned(),
                    region,
                },
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                scale_percent: 100,
                frames_per_second: 144,
            },
            CaptureApproval {
                capture: 92,
                source: DesktopCaptureSource::Window {
                    window: 1234,
                    region,
                    include_popups: true,
                    chrome: Vec::new(),
                },
                cursor_mode: DesktopCaptureCursorMode::Embedded,
                scale_percent: 200,
                frames_per_second: 240,
            },
        ]
    }

    fn graph_for_test(trace: &std::rc::Rc<std::cell::RefCell<GraphTrace>>) -> TestGraph {
        trace.borrow_mut().events.push(("create", 0));
        TestGraph {
            trace: trace.clone(),
            fail_add: false,
            fail_finish: false,
            cancel_finish: false,
        }
    }

    fn method(interface: &str, member: &str, body: Vec<Value>, sender: &str) -> Message {
        crate::test_dbus::portal_call(sender, 7, interface, member, body)
    }

    fn options(entries: Vec<(&str, Value)>) -> Value {
        dictionary(entries)
    }

    fn bytestring(bytes: &[u8]) -> Value {
        Value::Array {
            element: "y".to_owned(),
            items: bytes
                .iter()
                .copied()
                .chain(std::iter::once(0))
                .map(Value::Byte)
                .collect(),
        }
    }

    fn filter(label: &str, rules: &[(u32, &str)]) -> Value {
        Value::Struct(vec![
            Value::Str(label.to_owned()),
            Value::Array {
                element: "(us)".to_owned(),
                items: rules
                    .iter()
                    .map(|(kind, pat)| {
                        Value::Struct(vec![Value::Uint32(*kind), Value::Str((*pat).to_owned())])
                    })
                    .collect(),
            },
        ])
    }

    fn filters(items: Vec<Value>) -> Value {
        Value::Array {
            element: "(sa(us))".to_owned(),
            items,
        }
    }

    fn choices(items: Vec<Value>) -> Value {
        Value::Array {
            element: "(ssa(ss)s)".to_owned(),
            items,
        }
    }

    fn choice(id: &str, label: &str, opts: &[(&str, &str)], selected: &str) -> Value {
        Value::Struct(vec![
            Value::Str(id.to_owned()),
            Value::Str(label.to_owned()),
            Value::Array {
                element: "(ss)".to_owned(),
                items: opts
                    .iter()
                    .map(|(k, v)| {
                        Value::Struct(vec![
                            Value::Str((*k).to_owned()),
                            Value::Str((*v).to_owned()),
                        ])
                    })
                    .collect(),
            },
            Value::Str(selected.to_owned()),
        ])
    }

    fn test_session(owner: &str, created: bool, selected: bool) -> PortalSession {
        PortalSession {
            remote: false,
            devices_selecting: false,
            devices_selected: false,
            control: None,
            eis: None,
            owner: owner.to_owned(),
            origin_pid: Some(std::process::id()),
            created,
            selecting: false,
            selected,
            starting: false,
            stream: None,
        }
    }

    fn created_session(service: &mut PortalService) {
        service
            .sessions
            .insert(SESSION.to_owned(), test_session(OWNER, true, false));
    }

    fn insert_request(
        service: &mut PortalService,
        path: &str,
        kind: RequestKind,
    ) -> Arc<AtomicBool> {
        let cancelled = Arc::new(AtomicBool::new(false));
        service.requests.insert(
            path.to_owned(),
            PortalRequest {
                owner: OWNER.to_owned(),
                origin_pid: Some(std::process::id()),
                kind,
                cancelled: cancelled.clone(),
            },
        );
        cancelled
    }

    #[track_caller]
    fn send_answer(service: &PortalService, request: &str, outcome: WorkerOutcome) {
        service
            .answers
            .send(WorkerAnswer {
                request: request.to_owned(),
                outcome,
                _worker: CounterPermit {
                    count: Arc::new(AtomicUsize::new(1)),
                },
            })
            .unwrap();
    }

    #[test]
    fn an_approved_stream_waits_for_rendering_and_keeps_cancellation_and_a_setup_deadline() {
        seeddesk_test_seal::seal_test!();
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(desktop_service::SERVICE_CALL);
        let endpoint = PolicyEndpoint::at(directory.path().join("stream-start"));
        let uid = crate::test_dbus::current_uid();
        let listener = desktop_service::bind_listener(endpoint.path(), uid).unwrap();
        enum Completion {
            Rendered,
            Cancelled,
            Stalled,
        }
        for completion in [
            Completion::Rendered,
            Completion::Cancelled,
            Completion::Stalled,
        ] {
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = cancelled.clone();
            let policy = endpoint.clone();
            let worker = thread::spawn(move || {
                let output = std::fs::File::open("/dev/null").unwrap().into();
                begin_approved_stream(
                    &policy,
                    SESSION,
                    91,
                    &output,
                    Some(std::process::id()),
                    &worker_cancelled,
                )
            });
            let incoming = desktop_service::accept_call(&listener, uid).unwrap();
            assert!(matches!(
                portal::decode_policy_call(&incoming.body).unwrap(),
                PolicyCall::BeginStream { session_handle, capture: 91 } if session_handle == SESSION
            ));
            assert!(incoming.descriptor.is_some());
            let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
            let bound = || seeddesk_test_seal::hang_guard::remaining(guard);
            assert!(clock.still_waiting(desktop_service::SERVICE_CALL, &bound));
            clock.advance(portal::PORTAL_TRANSPORT_TIMEOUT + Duration::from_secs(1));
            assert!(clock.still_waiting(desktop_service::SERVICE_CALL, &bound));
            match completion {
                Completion::Rendered => {
                    desktop_service::answer_call(
                        &incoming.connection,
                        &portal::encode_policy_reply(PolicyReply::StreamStarted {
                            width: 4,
                            height: 2,
                        })
                        .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(
                        worker.join().unwrap().unwrap(),
                        PolicyReply::StreamStarted {
                            width: 4,
                            height: 2
                        }
                    ));
                }
                Completion::Cancelled => {
                    cancelled.store(true, Ordering::Release);
                    assert!(format!("{:#}", worker.join().unwrap().unwrap_err())
                        .contains("desktop service call was cancelled"));
                    assert!(desktop_service::connection_closed(&incoming.connection));
                }
                Completion::Stalled => {
                    clock.advance(portal::PORTAL_POLICY_TIMEOUT);
                    assert!(format!("{:#}", worker.join().unwrap().unwrap_err())
                        .contains("desktop service call timed out"));
                    assert!(desktop_service::connection_closed(&incoming.connection));
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "must not address the live session")]
    fn a_portal_cannot_be_built_for_the_live_sessions_service() {
        let _ = PortalService::new(PolicyEndpoint::for_session(crate::test_dbus::current_uid()));
    }

    #[test]
    fn capture_graph_approval_failure_and_stream_metadata_contracts() {
        let approvals = approved_sources();
        let expected: Vec<_> = approvals.iter().map(|a| a.source.clone()).collect();
        let trace = std::rc::Rc::new(std::cell::RefCell::new(GraphTrace::default()));
        let (graph, (), sources) = start_approved_graph(
            PolicyReply::CapturesApproved {
                streams: approvals.clone(),
            },
            &AtomicBool::new(false),
            |capture| {
                assert_eq!(capture, 91);
                Ok(graph_for_test(&trace))
            },
            |capture, _| {
                trace.borrow_mut().events.push(("begin", capture));
                let a = approvals.iter().find(|a| a.capture == capture).unwrap();
                let (w, h) = capture_device_size(a.source.region(), a.scale_percent);
                Ok(PolicyReply::StreamStarted {
                    width: w as u32,
                    height: h as u32,
                })
            },
        )
        .unwrap();
        assert_eq!(sources, expected);
        assert_eq!(
            trace.borrow().events,
            vec![
                ("create", 0),
                ("add", 91),
                ("begin", 91),
                ("add", 92),
                ("begin", 92),
                ("finish", 0)
            ]
        );
        assert_eq!(trace.borrow().live, BTreeSet::from([91, 92]));
        let nodes = [
            portal::PipeWireNode {
                id: 8,
                serial: 1008,
                width: 4,
                height: 2,
                frames_per_second: 144,
            },
            portal::PipeWireNode {
                id: 7,
                serial: 1007,
                width: 8,
                height: 4,
                frames_per_second: 240,
            },
        ];
        let Value::Array { items, .. } = stream_response(&sources, &nodes) else {
            panic!("stream tuples")
        };
        assert_eq!(items.len(), 2);
        for (i, item) in items.iter().enumerate() {
            let Value::Struct(fields) = item else {
                panic!("stream tuple")
            };
            assert_eq!(fields[0], Value::Uint32(nodes[i].id));
            assert_eq!(
                fields[1].entry("source_type"),
                Some(&Value::Uint32(if i == 0 {
                    portal::SOURCE_MONITOR
                } else {
                    portal::SOURCE_WINDOW
                }))
            );
            assert_eq!(
                fields[1].entry("pipewire-serial"),
                Some(&Value::Uint64(nodes[i].serial))
            );
            assert_eq!(
                fields[1].entry("size"),
                Some(&Value::Struct(vec![Value::Int32(4), Value::Int32(2)]))
            );
            assert_eq!(
                fields[1].entry("position"),
                (i == 0).then_some(&Value::Struct(vec![Value::Int32(10), Value::Int32(20)]))
            );
        }
        drop(graph);
        assert!(trace.borrow().live.is_empty());

        for failure in [
            "add",
            "dimensions",
            "refused",
            "finish",
            "cancel",
            "cancel_finish",
        ] {
            let trace = std::rc::Rc::new(std::cell::RefCell::new(GraphTrace::default()));
            let cancelled = AtomicBool::new(false);
            let outcome = start_approved_graph(
                PolicyReply::CapturesApproved {
                    streams: approvals.clone(),
                },
                &cancelled,
                |_| {
                    let mut g = graph_for_test(&trace);
                    g.fail_add = failure == "add";
                    g.fail_finish = failure == "finish";
                    g.cancel_finish = failure == "cancel_finish";
                    Ok(g)
                },
                |capture, _| {
                    trace.borrow_mut().events.push(("begin", capture));
                    if capture == 92 {
                        if failure == "refused" {
                            return Ok(PolicyReply::Refused {
                                reason: Refusal::SourceGone,
                            });
                        }
                        if failure == "cancel" {
                            cancelled.store(true, Ordering::Release);
                        }
                    }
                    let a = approvals.iter().find(|a| a.capture == capture).unwrap();
                    let (w, h) = capture_device_size(a.source.region(), a.scale_percent);
                    Ok(PolicyReply::StreamStarted {
                        width: w as u32 + u32::from(failure == "dimensions" && capture == 92),
                        height: h as u32,
                    })
                },
            );
            assert!(
                outcome.is_err() && trace.borrow().live.is_empty(),
                "{failure}"
            );
            if matches!(failure, "cancel" | "cancel_finish") {
                assert!(matches!(
                    outcome,
                    Err(WorkFailure::Refused(Refusal::Cancelled))
                ));
            }
        }

        let mut duplicate = approvals.clone();
        duplicate[1].capture = duplicate[0].capture;
        for (streams, cancelled) in [
            (Vec::new(), false),
            (duplicate, false),
            (approvals.clone(), true),
        ] {
            assert!(start_approved_graph::<TestGraph>(
                PolicyReply::CapturesApproved { streams },
                &AtomicBool::new(cancelled),
                |_| panic!("must not start graph"),
                |_, _| panic!("must not start source"),
            )
            .is_err());
        }

        let approval = approvals[0].clone();
        let trace = std::rc::Rc::new(std::cell::RefCell::new(GraphTrace::default()));
        let (graph, (), sources) = start_approved_graph(
            PolicyReply::CaptureApproved {
                capture: approval.capture,
                source: approval.source.clone(),
                cursor_mode: approval.cursor_mode,
                scale_percent: approval.scale_percent,
                frames_per_second: approval.frames_per_second,
            },
            &AtomicBool::new(false),
            |_| Ok(graph_for_test(&trace)),
            |capture, _| {
                assert_eq!(capture, 91);
                Ok(PolicyReply::StreamStarted {
                    width: 4,
                    height: 2,
                })
            },
        )
        .unwrap();
        assert_eq!(
            (sources, trace.borrow().live.clone()),
            (vec![approval.source], BTreeSet::from([91]))
        );
        drop(graph);
        assert!(trace.borrow().live.is_empty());

        let monitor = DesktopCaptureSource::Monitor {
            display: "card0-DP-1".to_owned(),
            region: seeddesk_core::model::Rect {
                x: 640,
                y: 0,
                width: 960,
                height: 540,
            },
        };
        let props = dictionary(stream_properties(
            &monitor,
            portal::PipeWireNode {
                id: 91,
                serial: 1200,
                width: 1920,
                height: 1080,
                frames_per_second: 30,
            },
        ));
        assert_eq!(
            props.entry("size").and_then(Value::as_struct),
            Some([Value::Int32(960), Value::Int32(540)].as_slice())
        );
        assert_eq!(
            props.entry("position").and_then(Value::as_struct),
            Some([Value::Int32(640), Value::Int32(0)].as_slice())
        );
        assert_eq!(
            props.entry("pipewire-serial").and_then(Value::as_i64),
            Some(1200)
        );
    }

    #[test]
    fn file_chooser_parsing_paging_selection_and_flush_contracts() {
        let image = filter("Images", &[(0, "*.[pP][nN][gG]"), (1, "image/*")]);
        let open = method(
            FILE_CHOOSER_INTERFACE,
            "OpenFile",
            vec![
                Value::Str("wayland:trusted-parent".to_owned()),
                Value::Str("Import pictures".to_owned()),
                options(vec![
                    ("handle_token", Value::Str("open_images".to_owned())),
                    ("accept_label", Value::Str("_Import".to_owned())),
                    ("modal", Value::Bool(false)),
                    ("multiple", Value::Bool(true)),
                    ("directory", Value::Bool(false)),
                    ("filters", filters(vec![image.clone()])),
                    ("current_filter", image.clone()),
                    (
                        "choices",
                        choices(vec![
                            choice(
                                "encoding",
                                "Encoding",
                                &[("utf8", "Unicode"), ("latin1", "Western")],
                                "latin1",
                            ),
                            choice("readonly", "Read only", &[], ""),
                        ]),
                    ),
                    ("current_folder", bytestring(b"/tmp/raw-\xff")),
                ]),
            ],
            OWNER,
        );
        let (token, parsed) = parse_file_chooser_call(&open).unwrap();
        assert_eq!(token, "open_images");
        assert_eq!(parsed.parent_window, "wayland:trusted-parent");
        assert_eq!(parsed.title, "Import pictures");
        assert_eq!(parsed.accept_label.as_deref(), Some("_Import"));
        assert!(!parsed.modal);
        assert_eq!(
            parsed.kind,
            portal::FileChooserKind::OpenFile {
                multiple: true,
                directory: false
            }
        );
        assert_eq!(parsed.filters.len(), 1);
        assert_eq!(parsed.current_filter.as_ref(), parsed.filters.first());
        assert_eq!(
            parsed.current_folder.as_deref(),
            Some(b"/tmp/raw-\xff".as_slice())
        );
        assert_eq!(parsed.choices[0].selected, "latin1");
        assert_eq!(parsed.choices[1].selected, "false");

        let save = method(
            FILE_CHOOSER_INTERFACE,
            "SaveFile",
            vec![
                Value::Str(String::new()),
                Value::Str("Export".to_owned()),
                options(vec![
                    ("current_folder", bytestring(b"/tmp")),
                    ("current_file", bytestring(b"/tmp/old.txt")),
                    ("current_name", Value::Str("new.txt".to_owned())),
                ]),
            ],
            OWNER,
        );
        let (_, save) = parse_file_chooser_call(&save).unwrap();
        assert_eq!(save.kind, portal::FileChooserKind::SaveFile);
        assert_eq!(
            save.current_file.as_deref(),
            Some(b"/tmp/old.txt".as_slice())
        );
        assert_eq!(save.current_name.as_deref(), Some("new.txt"));
        let many = method(
            FILE_CHOOSER_INTERFACE,
            "SaveFiles",
            vec![
                Value::Str(String::new()),
                Value::Str("Export files".to_owned()),
                options(vec![(
                    "files",
                    Value::Array {
                        element: "ay".to_owned(),
                        items: vec![bytestring(b"one.txt"), bytestring(b"raw-\xff")],
                    },
                )]),
            ],
            OWNER,
        );
        assert_eq!(
            parse_file_chooser_call(&many).unwrap().1.kind,
            portal::FileChooserKind::SaveFiles {
                files: vec![b"one.txt".to_vec(), b"raw-\xff".to_vec()]
            }
        );

        // Choice limit stays 16 even for access lookalikes.
        let mut items: Vec<_> = (0..portal::MAX_FILE_CHOOSER_CHOICES)
            .map(|i| choice(&format!("client-{i}"), "Client choice", &[], "false"))
            .collect();
        assert_eq!(
            option_file_chooser_choices(&options(vec![("choices", choices(items.clone()))]))
                .unwrap()
                .len(),
            portal::MAX_FILE_CHOOSER_CHOICES
        );
        items.push(choice(
            "seeddesk-open-access-0123456789abcdef0123456789abcdef",
            "Access",
            &[("read_only", "Read-only"), ("editable", "Editable")],
            "read_only",
        ));
        assert!(option_file_chooser_choices(&options(vec![("choices", choices(items))])).is_err());

        let png_filter = filter("Images", &[(1, "image/png")]);
        let text_filter = filter("Text", &[(0, "*.txt")]);
        let standalone = method(
            FILE_CHOOSER_INTERFACE,
            "OpenFile",
            vec![
                Value::Str(String::new()),
                Value::Str("Open".into()),
                options(vec![("current_filter", text_filter.clone())]),
            ],
            OWNER,
        );
        assert_eq!(
            parse_file_chooser_call(&standalone)
                .unwrap()
                .1
                .current_filter
                .unwrap()
                .label,
            "Text"
        );
        for bad in [
            method(
                FILE_CHOOSER_INTERFACE,
                "OpenFile",
                vec![
                    Value::Str(String::new()),
                    Value::Str("Open".into()),
                    options(vec![
                        ("filters", filters(vec![png_filter])),
                        ("current_filter", text_filter),
                    ]),
                ],
                OWNER,
            ),
            method(
                FILE_CHOOSER_INTERFACE,
                "SaveFile",
                vec![
                    Value::Str(String::new()),
                    Value::Str("Save".into()),
                    options(vec![(
                        "current_folder",
                        Value::Array {
                            element: "y".into(),
                            items: b"/tmp".iter().copied().map(Value::Byte).collect(),
                        },
                    )]),
                ],
                OWNER,
            ),
            method(
                FILE_CHOOSER_INTERFACE,
                "SaveFiles",
                vec![
                    Value::Str(String::new()),
                    Value::Str("Save".into()),
                    options(vec![(
                        "files",
                        Value::Array {
                            element: "ay".into(),
                            items: vec![bytestring(b"../escape")],
                        },
                    )]),
                ],
                OWNER,
            ),
        ] {
            assert!(parse_file_chooser_call(&bad).is_err());
        }

        let selection = portal::FileChooserSelection {
            paths: Vec::new(),
            choices: vec![("encoding".into(), "utf8".into())],
            current_filter: None,
            overwrite_approved: Vec::new(),
        };
        let cancelled = AtomicBool::new(false);
        for count in [31, 32, 33] {
            let paths: Vec<_> = (0..count)
                .map(|i| format!("/folder/{i:02}").into_bytes())
                .collect();
            let result = pull_selection(selection.clone(), "one", &cancelled, |page, offset| {
                assert_eq!(offset, 0);
                let begin = page * 11;
                let end = (begin + 11).min(paths.len());
                Ok(PolicyReply::FileSelectionPage {
                    transfer: "one".into(),
                    page,
                    offset,
                    next_page: page + 1,
                    next_offset: 0,
                    paths: paths[begin..end].to_vec(),
                    replacing: Vec::new(),
                    done: end == paths.len(),
                })
            })
            .unwrap();
            assert_eq!(
                (result.paths, result.choices),
                (paths, selection.choices.clone())
            );
        }
        for mode in 0..4 {
            assert!(
                pull_selection(selection.clone(), "one", &cancelled, |page, offset| Ok(
                    PolicyReply::FileSelectionPage {
                        transfer: if mode == 0 { "foreign" } else { "one" }.into(),
                        page: page + usize::from(mode == 1),
                        offset,
                        next_page: if mode == 2 { page } else { page + 1 },
                        next_offset: 0,
                        paths: if mode == 3 {
                            Vec::new()
                        } else {
                            vec![b"/valid".to_vec()]
                        },
                        replacing: Vec::new(),
                        done: true,
                    }
                ))
                .is_err()
            );
        }
        let mid_cancel = pull_selection(selection.clone(), "one", &cancelled, |page, offset| {
            Ok(if page == 0 {
                PolicyReply::FileSelectionPage {
                    transfer: "one".into(),
                    page,
                    offset,
                    next_page: 1,
                    next_offset: 0,
                    paths: vec![b"/first".to_vec()],
                    replacing: Vec::new(),
                    done: false,
                }
            } else {
                PolicyReply::Refused {
                    reason: Refusal::Cancelled,
                }
            })
        });
        let Err(WorkFailure::Refused(Refusal::Cancelled)) = mid_cancel else {
            panic!("cancelled pull")
        };
        cancelled.store(true, Ordering::Release);
        assert!(
            pull_selection(selection, "one", &cancelled, |_, _| panic!("pre-cancelled")).is_err()
        );

        let mut service = PortalService::new(test_service::endpoint());
        let retired = "/org/freedesktop/portal/desktop/request/1_20/retired";
        insert_request(&mut service, retired, RequestKind::FileChooser);
        send_answer(
            &service,
            retired,
            WorkerOutcome::FileChooser(FileChooserResult::Refused(Refusal::Cancelled)),
        );
        let msgs = service.poll();
        assert_eq!(
            (msgs.len(), msgs[0].destination.as_deref(), &msgs[0].body[0]),
            (1, Some(OWNER), &Value::Uint32(1))
        );
        assert!(service.unflushed_file_selections.is_empty());

        let directory = tempfile::tempdir().unwrap();
        let selected = directory.path().join("selected.txt");
        seeddesk_atomic_file::write(&selected, b"selected").unwrap();
        let filter_model = portal::FileChooserFilter {
            label: "Text".to_owned(),
            rules: vec![portal::FileChooserFilterRule {
                kind: 0,
                pattern: "*.txt".to_owned(),
            }],
        };
        let mut chooser_req = portal::FileChooserRequest {
            parent_window: String::new(),
            title: "Open".to_owned(),
            accept_label: None,
            modal: true,
            kind: portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            filters: vec![filter_model.clone()],
            current_filter: Some(filter_model.clone()),
            choices: vec![portal::FileChooserChoice {
                id: "encoding".to_owned(),
                label: "Encoding".to_owned(),
                options: vec![("utf8".to_owned(), "Unicode".to_owned())],
                selected: "utf8".to_owned(),
            }],
            current_folder: Some(directory.path().as_os_str().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
        };
        let owned = portal_documents::open_access::OpenAccessChoice::insert(
            &mut chooser_req,
            "Access",
            "Read-only",
            "Editable",
        )
        .unwrap();
        let mut sel = portal::FileChooserSelection {
            paths: vec![selected.as_os_str().as_bytes().to_vec()],
            choices: vec![
                ("encoding".to_owned(), "utf8".to_owned()),
                (
                    chooser_req.choices.last().unwrap().id.clone(),
                    "editable".to_owned(),
                ),
            ],
            current_filter: Some(filter_model.clone()),
            overwrite_approved: Vec::new(),
        };
        let access = portal_documents::classify_caller(std::process::id()).unwrap();
        let documents = portal_documents::open_access::prepare_selection_with_choice(
            None,
            &access,
            &chooser_req,
            Some(&owned),
            &mut sel,
        )
        .unwrap();
        let req_path = "/org/freedesktop/portal/desktop/request/1_20/files";
        insert_request(&mut service, req_path, RequestKind::FileChooser);
        send_answer(
            &service,
            req_path,
            WorkerOutcome::FileChooser(FileChooserResult::Chosen(Box::new(
                PreparedFileSelection {
                    documents,
                    choices: sel.choices,
                    current_filter: sel.current_filter,
                },
            ))),
        );
        let msgs = service.poll();
        assert_eq!(
            (msgs.len(), msgs[0].destination.as_deref(), &msgs[0].body[0]),
            (1, Some(OWNER), &Value::Uint32(RESPONSE_SUCCESS))
        );
        let res = &msgs[0].body[1];
        assert_eq!(
            res.entry("uris").and_then(Value::as_array),
            Some([Value::Str(format!("file://{}", selected.display()))].as_slice())
        );
        assert_eq!(
            res.entry("choices").map(Value::signature).as_deref(),
            Some("a(ss)")
        );
        assert_eq!(
            res.entry("choices"),
            Some(&file_chooser_choices_value(&[(
                "encoding".into(),
                "utf8".into()
            )]))
        );
        assert_eq!(
            res.entry("current_filter"),
            Some(&file_chooser_filter_value(&filter_model))
        );
        assert_eq!(service.unflushed_file_selections.len(), 1);
        service.messages_flushed();
        assert!(service.unflushed_file_selections.is_empty());
    }

    #[test]
    fn portal_properties_introspection_tokens_and_argument_validation() {
        let sc_contract = PropertiesContract {
            unknown_properties: &["Missing"],
            malformed_error: Some(DBUS_INVALID_ARGS),
            foreign_interface: Some(ForeignInterface::Error(UNKNOWN_INTERFACE)),
            ..PropertiesContract::new(
                OWNER,
                PORTAL_PATH,
                SCREENCAST_INTERFACE,
                &[
                    ("version", Value::Uint32(portal::SCREENCAST_VERSION)),
                    (
                        "AvailableSourceTypes",
                        Value::Uint32(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW),
                    ),
                    (
                        "AvailableCursorModes",
                        Value::Uint32(portal::CURSOR_HIDDEN | portal::CURSOR_EMBEDDED),
                    ),
                ],
            )
        };
        assert_properties_contract(|m| Some(vec![portal_properties(m)]), &sc_contract);
        let fc_contract = PropertiesContract::new(
            OWNER,
            PORTAL_PATH,
            FILE_CHOOSER_INTERFACE,
            &[("version", Value::Uint32(portal::FILE_CHOOSER_VERSION))],
        );
        assert_properties_contract(|m| Some(vec![portal_properties(m)]), &fc_contract);
        let sess_contract = PropertiesContract {
            unknown_properties: &["Unknown"],
            malformed_error: Some(DBUS_INVALID_ARGS),
            foreign_interface: Some(ForeignInterface::Error(UNKNOWN_INTERFACE)),
            ..PropertiesContract::new(
                OWNER,
                SESSION,
                SESSION_INTERFACE,
                &[("version", Value::Uint32(1))],
            )
        };
        assert_properties_contract(|m| Some(vec![session_properties(m)]), &sess_contract);
        let closed = closed_signal(SESSION, OWNER);
        assert_eq!(closed.destination.as_deref(), Some(OWNER));
        assert_eq!(closed.body, [empty_dictionary()]);
        assert_eq!(closed.body[0].signature(), "a{sv}");

        assert_introspection(
            crate::appearance::INTROSPECTION,
            &[
                FILE_CHOOSER_INTERFACE,
                "OpenFile",
                "SaveFile",
                "SaveFiles",
                SCREENCAST_INTERFACE,
                SCREENSHOT_INTERFACE,
                "OpenPipeWireRemote",
                REMOTE_INTERFACE,
                "PickColor",
            ],
            &[],
            None,
        );
        assert_introspection(REQUEST_INTROSPECTION, &["Response"], &[], None);
        assert_introspection(
            SESSION_INTROSPECTION,
            &[
                "Closed",
                "type=\"a{sv}\" name=\"details\"",
                "name=\"version\" type=\"u\"",
            ],
            &[],
            None,
        );

        assert!(valid_token("one_2"));
        for bad in [
            "",
            "one/two",
            &"x".repeat(portal::MAX_PORTAL_HANDLE_BYTES + 1),
        ] {
            assert!(!valid_token(bad), "{bad}");
        }
        assert_eq!(
            handle_path(REQUEST_PREFIX, ":1.42", "one_2"),
            "/org/freedesktop/portal/desktop/request/1_42/one_2"
        );
        assert_eq!(
            handle_path(REQUEST_PREFIX, ":1.bad-name", "token"),
            "/org/freedesktop/portal/desktop/request/1_bad_name/token"
        );
        let duplicate = options(vec![
            ("handle_token", Value::Str("one".into())),
            ("handle_token", Value::Str("two".into())),
        ]);
        let malformed = Value::Array {
            element: "{sv}".into(),
            items: vec![Value::Str("not a dictionary entry".into())],
        };
        assert!(
            exact_dictionary(Some(&duplicate)).is_none()
                && exact_dictionary(Some(&malformed)).is_none()
        );

        assert_eq!(
            response_for_policy(Ok(PolicyReply::Refused {
                reason: Refusal::Cancelled
            })),
            (RESPONSE_CANCELLED, empty_dictionary())
        );
        assert_eq!(
            response_for_policy(Ok(PolicyReply::Refused {
                reason: Refusal::Unsupported
            }))
            .0,
            RESPONSE_OTHER
        );

        let mut service = PortalService::new(test_service::endpoint());
        assert_rejected_calls(
            |m| service.handle(m),
            [
                (
                    method(
                        SCREENCAST_INTERFACE,
                        "CreateSession",
                        vec![options(Vec::new()), Value::Bool(true)],
                        OWNER,
                    ),
                    INVALID_ARGUMENT,
                ),
                (
                    method(
                        SCREENSHOT_INTERFACE,
                        "Screenshot",
                        vec![
                            Value::ObjectPath("/not/a/string".into()),
                            options(Vec::new()),
                        ],
                        OWNER,
                    ),
                    INVALID_ARGUMENT,
                ),
            ],
        );

        let live = desktop_service::socket_path(crate::test_dbus::current_uid());
        let endpoint = test_service::endpoint();
        let independent = test_service::start();
        assert_ne!(endpoint.path(), live.as_path());
        assert_ne!(endpoint.path(), independent.path());
        assert!(endpoint
            .path()
            .to_str()
            .is_some_and(|n| n.starts_with("@seeddesk-desktop-service-test-")));
        for ep in [&endpoint, &independent] {
            assert_eq!(
                policy_call_with_timeout(
                    ep,
                    &PolicyCall::CancelRequest {
                        request_handle: "/org/freedesktop/portal/desktop/request/1_20/probe".into()
                    },
                    None,
                    None,
                    Duration::from_secs(10),
                )
                .unwrap(),
                PolicyReply::Refused {
                    reason: Refusal::Unsupported
                }
            );
        }
    }

    #[test]
    fn screencast_session_lifecycle_handle_history_and_backpressure() {
        let mut portal = PortalService::new(test_service::endpoint());
        let generic = method(
            SCREENCAST_INTERFACE,
            "CreateSession",
            vec![options(vec![
                ("handle_token", Value::Str("generic_create".into())),
                ("session_handle_token", Value::Str("generic_session".into())),
            ])],
            OWNER,
        );
        let reply = portal.handle_from(&generic, None).unwrap().pop().unwrap();
        assert_eq!(reply.kind, MessageKind::MethodReturn);
        assert_eq!(
            portal.sessions["/org/freedesktop/portal/desktop/session/1_20/generic_session"]
                .origin_pid,
            None
        );

        let create = method(
            SCREENCAST_INTERFACE,
            "CreateSession",
            vec![options(vec![
                ("handle_token", Value::Str("create".into())),
                ("session_handle_token", Value::Str("session".into())),
            ])],
            OWNER,
        );
        assert_eq!(
            portal.handle(&create).unwrap()[0].body[0].as_str(),
            Some("/org/freedesktop/portal/desktop/request/1_20/create")
        );
        portal.sessions.get_mut(SESSION).unwrap().created = true;
        let select = method(
            SCREENCAST_INTERFACE,
            "SelectSources",
            vec![
                Value::ObjectPath(SESSION.to_owned()),
                options(vec![
                    ("handle_token", Value::Str("select".into())),
                    (
                        "types",
                        Value::Uint32(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW),
                    ),
                    ("multiple", Value::Bool(false)),
                    ("cursor_mode", Value::Uint32(portal::CURSOR_EMBEDDED)),
                ]),
            ],
            OWNER,
        );
        assert_eq!(
            portal.handle(&select).unwrap()[0].body[0].as_str(),
            Some("/org/freedesktop/portal/desktop/request/1_20/select")
        );
        let state = portal.sessions.get_mut(SESSION).unwrap();
        state.selecting = false;
        state.selected = true;
        let stolen = method(
            SCREENCAST_INTERFACE,
            "Start",
            vec![
                Value::ObjectPath(SESSION.into()),
                Value::Str(String::new()),
                options(vec![("handle_token", Value::Str("stolen".into()))]),
            ],
            ":1.21",
        );
        assert_error_reply(&portal.handle(&stolen).unwrap(), NOT_ALLOWED);
        let start = method(
            SCREENCAST_INTERFACE,
            "Start",
            vec![
                Value::ObjectPath(SESSION.into()),
                Value::Str(String::new()),
                options(vec![("handle_token", Value::Str("start".into()))]),
            ],
            OWNER,
        );
        assert_eq!(
            portal.handle(&start).unwrap()[0].body[0].as_str(),
            Some("/org/freedesktop/portal/desktop/request/1_20/start")
        );
        assert!(portal.sessions[SESSION].starting);

        // CreateSession response keeps historical string session_handle type.
        let mut s = PortalService::new(test_service::endpoint());
        let creq = "/org/freedesktop/portal/desktop/request/1_20/create";
        s.sessions
            .insert(SESSION.to_owned(), test_session(OWNER, false, false));
        insert_request(
            &mut s,
            creq,
            RequestKind::Create {
                session: SESSION.to_owned(),
            },
        );
        send_answer(
            &s,
            creq,
            WorkerOutcome::Policy(Box::new(Ok(PolicyReply::Accepted))),
        );
        let resp = s.poll();
        assert_eq!(resp.len(), 1);
        assert!(
            matches!(resp[0].body[1].entry("session_handle"), Some(Value::Str(p)) if p == SESSION)
        );

        let mut s = PortalService::new(test_service::endpoint());
        created_session(&mut s);
        let guessed = method(
            SCREENCAST_INTERFACE,
            "SelectSources",
            vec![
                Value::ObjectPath(SESSION.into()),
                options(vec![("types", Value::Uint32(4))]),
            ],
            ":1.21",
        );
        let _ = s.handle(&guessed).unwrap();
        assert!(s.sessions.contains_key(SESSION) && s.poll().is_empty());
        let bad_cursor = method(
            SCREENCAST_INTERFACE,
            "SelectSources",
            vec![
                Value::ObjectPath(SESSION.into()),
                options(vec![("cursor_mode", Value::Uint32(4))]),
            ],
            OWNER,
        );
        assert_error_reply(&s.handle(&bad_cursor).unwrap(), INVALID_ARGUMENT);
        assert!(!s.sessions.contains_key(SESSION));
        let closed = s.poll();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].interface.as_deref(), Some(SESSION_INTERFACE));
        assert_eq!(closed[0].member.as_deref(), Some("Closed"));
        assert_eq!(closed[0].destination.as_deref(), Some(OWNER));
        assert!(s.poll().is_empty());

        created_session(&mut s);
        let restore = method(
            SCREENCAST_INTERFACE,
            "SelectSources",
            vec![
                Value::ObjectPath(SESSION.into()),
                options(vec![
                    ("handle_token", Value::Str("restore".into())),
                    ("restore_token", Value::Str("unrecognized".into())),
                ]),
            ],
            OWNER,
        );
        assert_eq!(
            s.handle(&restore).unwrap()[0].body[0].as_str(),
            Some("/org/freedesktop/portal/desktop/request/1_20/restore")
        );
        assert!(s.sessions[SESSION].selecting);

        let mut s = PortalService::new(test_service::endpoint());
        let shared = handle_path(REQUEST_PREFIX, OWNER, "shared");
        s.replace_external_request_handles([shared.clone()]);
        let collide = method(
            SCREENCAST_INTERFACE,
            "CreateSession",
            vec![options(vec![
                ("handle_token", Value::Str("shared".into())),
                ("session_handle_token", Value::Str("sep".into())),
            ])],
            OWNER,
        );
        assert_error_reply(&s.handle(&collide).unwrap(), INVALID_ARGUMENT);
        assert!(s.sessions.is_empty() && s.requests.is_empty());
        let old: Vec<_> = (0..2_048)
            .map(|i| handle_path(REQUEST_PREFIX, OWNER, &format!("old_{i}")))
            .collect();
        s.remember_handles(old.iter().map(String::as_str));
        let (req, sess) = (
            handle_path(REQUEST_PREFIX, OWNER, "fresh"),
            handle_path(SESSION_PREFIX, OWNER, "fresh"),
        );
        assert!(s.handles_available([req.as_str(), sess.as_str()]));
        s.remember_handles([req.as_str(), sess.as_str()]);
        for spent in [
            old[0].as_str(),
            old[2047].as_str(),
            req.as_str(),
            sess.as_str(),
            shared.as_str(),
        ] {
            assert!(!s.handles_available([spent]));
        }

        let mut s = PortalService::new(test_service::endpoint());
        let path = "/org/freedesktop/portal/desktop/request/1_20/screenshot";
        insert_request(&mut s, path, RequestKind::Screenshot);
        let replies = s
            .handle(&close_call(OWNER, path, REQUEST_INTERFACE))
            .unwrap();
        assert_eq!(
            (replies.len(), replies[0].kind),
            (1, MessageKind::MethodReturn)
        );
        assert!(s.poll().is_empty());

        let screenshot = method(
            SCREENSHOT_INTERFACE,
            "Screenshot",
            vec![
                Value::Str(String::new()),
                options(vec![("handle_token", Value::Str("once".into()))]),
            ],
            OWNER,
        );
        let once_path = s.handle(&screenshot).unwrap()[0].body[0]
            .as_str()
            .unwrap()
            .to_owned();
        let _ = s
            .handle(&close_call(OWNER, &once_path, REQUEST_INTERFACE))
            .unwrap();
        assert_error_reply(&s.handle(&screenshot).unwrap(), INVALID_ARGUMENT);
        assert!(s.wait_duration().is_some());

        let mut s = PortalService::new(test_service::endpoint());
        created_session(&mut s);
        let other = "/org/freedesktop/portal/desktop/session/1_21/session";
        s.sessions
            .insert(other.to_owned(), test_session(":1.21", true, false));
        s.remember_handles([SESSION, other, path]);
        let cancelled = insert_request(&mut s, path, RequestKind::Screenshot);
        s.sender_disconnected(OWNER);
        assert!(
            !s.sessions.contains_key(SESSION)
                && !s.requests.contains_key(path)
                && s.sessions.contains_key(other)
        );
        assert!(cancelled.load(Ordering::Acquire));
        assert!(
            !s.handle_path_was_used(SESSION)
                && !s.handle_path_was_used(path)
                && s.handle_path_was_used(other)
        );
        s.answers
            .send(WorkerAnswer {
                request: path.into(),
                outcome: WorkerOutcome::Policy(Box::new(Ok(PolicyReply::Accepted))),
                _worker: CounterPermit::track(&s.active_workers),
            })
            .unwrap();
        assert!(s.poll().is_empty());

        let (jobs, arrived) = mpsc::channel();
        let cleanup = CleanupExecutor {
            jobs,
            pending: Arc::new(AtomicUsize::new(0)),
        };
        let mut s = PortalService::new(test_service::endpoint());
        s.cleanup = cleanup.clone();
        for i in 0..64 {
            cleanup.submit(
                &s.policy,
                PolicyCall::CloseSession {
                    session_handle: format!("{SESSION}_{i}"),
                },
                Some(42),
            );
        }
        assert_eq!(cleanup.pending(), 64);
        assert!(s.worker_permit().is_none());
        for i in 0..64 {
            let job = arrived.try_recv().unwrap();
            assert!(
                matches!(&job.call, PolicyCall::CloseSession { session_handle } if session_handle == &format!("{SESSION}_{i}"))
            );
            assert_eq!(job.origin_pid, Some(42));
        }
        assert_eq!(cleanup.pending(), 0);
        assert!(s.worker_permit().is_some());

        let workers = Arc::new(AtomicUsize::new(0));
        let permits: Vec<_> = (0..portal::MAX_PORTAL_REQUESTS)
            .map(|_| CounterPermit::acquire(&workers, portal::MAX_PORTAL_REQUESTS).unwrap())
            .collect();
        assert!(CounterPermit::acquire(&workers, portal::MAX_PORTAL_REQUESTS).is_none());
        drop(permits);
        assert_eq!(workers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn screenshot_cleanup_and_preclosed_worker_contracts() {
        let directory = tempfile::tempdir().unwrap();
        for cancelled in [false, true] {
            let path = directory.path().join("partial.png");
            seeddesk_atomic_file::write(&path, b"partial PNG").unwrap();
            let dest: OwnedFd = std::fs::File::open(&path).unwrap().into();
            let outcome = finish_screenshot_write(
                Err(anyhow!("lost")),
                &dest,
                "file:///partial.png".into(),
                path.clone(),
                &AtomicBool::new(cancelled),
            );
            assert!(!path.exists());
            assert!(if cancelled {
                matches!(outcome, Err(WorkFailure::Refused(Refusal::Cancelled)))
            } else {
                matches!(outcome, Err(WorkFailure::Failed(_)))
            });
        }
        let cancelled_path = directory.path().join("cancelled.png");
        seeddesk_atomic_file::write(&cancelled_path, b"png").unwrap();
        drop(WrittenScreenshot {
            uri: "file:///cancelled.png".into(),
            path: Some(cancelled_path.clone()),
        });
        assert!(!cancelled_path.exists());
        let approved = directory.path().join("approved.png");
        seeddesk_atomic_file::write(&approved, b"png").unwrap();
        let mut answer = WrittenScreenshot {
            uri: "file:///approved.png".into(),
            path: Some(approved.clone()),
        };
        assert_eq!(answer.response_uri(), "file:///approved.png");
        answer.commit();
        drop(answer);
        assert!(approved.exists());

        for is_stream in [true, false] {
            let ep = test_service::endpoint_for(if is_stream {
                "screencast-preclosed"
            } else {
                "screenshot-preclosed"
            });
            let service = PortalService::new(ep.clone());
            let ctx = WorkerContext {
                policy: ep,
                answers: service.answers.clone(),
                request: handle_path(REQUEST_PREFIX, OWNER, "preclosed"),
                origin_pid: Some(std::process::id()),
                cancelled: Arc::new(AtomicBool::new(true)),
                worker: service.worker_permit().unwrap(),
                cleanup: service.cleanup.clone(),
            };
            if is_stream {
                spawn_stream_worker(ctx, SESSION.to_owned());
            } else {
                spawn_screenshot_worker(ctx, true, 0);
            }
            let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
            let ans = service
                .arrived
                .recv_timeout(
                    guard.saturating_duration_since(seeddesk_test_seal::hang_guard::now()),
                )
                .unwrap();
            assert!(if is_stream {
                matches!(
                    ans.outcome,
                    WorkerOutcome::Stream(StreamResult::Refused(Refusal::Cancelled))
                )
            } else {
                matches!(
                    ans.outcome,
                    WorkerOutcome::Screenshot(ScreenshotResult::Refused(Refusal::Cancelled))
                )
            });
        }
    }

    #[test]
    fn closing_in_flight_questions_withdraws_their_policy_connections() {
        let cases = [
            (
                method(
                    FILE_CHOOSER_INTERFACE,
                    "OpenFile",
                    vec![
                        Value::Str(String::new()),
                        Value::Str("Open".into()),
                        options(vec![("handle_token", Value::Str("withdrawn".into()))]),
                    ],
                    OWNER,
                ),
                0u8,
            ),
            (
                method(
                    SCREENSHOT_INTERFACE,
                    "Screenshot",
                    vec![
                        Value::Str(String::new()),
                        options(vec![
                            ("handle_token", Value::Str("withdrawn".into())),
                            ("interactive", Value::Bool(true)),
                        ]),
                    ],
                    OWNER,
                ),
                1u8,
            ),
            (
                method(
                    SCREENCAST_INTERFACE,
                    "Start",
                    vec![
                        Value::ObjectPath(SESSION.into()),
                        Value::Str(String::new()),
                        options(vec![("handle_token", Value::Str("withdrawn".into()))]),
                    ],
                    OWNER,
                ),
                2u8,
            ),
        ];
        for (open, kind) in cases {
            let outcome = closing_a_question_withdraws_its_connection(open);
            assert!(match kind {
                0 => matches!(
                    outcome,
                    WorkerOutcome::FileChooser(FileChooserResult::Refused(Refusal::Cancelled))
                ),
                1 => matches!(
                    outcome,
                    WorkerOutcome::Screenshot(ScreenshotResult::Refused(Refusal::Cancelled))
                ),
                _ => matches!(
                    outcome,
                    WorkerOutcome::Stream(StreamResult::Refused(Refusal::Cancelled))
                ),
            });
        }
    }

    fn closing_a_question_withdraws_its_connection(open: Message) -> WorkerOutcome {
        let (asked, questions) = mpsc::channel::<OwnedFd>();
        let policy =
            crate::test_dbus::PolicyServer::start("question-close", None, move |incoming| {
                match portal::decode_policy_call(&incoming.body).unwrap() {
                    PolicyCall::FileChooserCapabilities => {
                        let _ = desktop_service::answer_call(
                            &incoming.connection,
                            &portal::encode_policy_reply(PolicyReply::FileChooserCapabilities {
                                paged_selection: false,
                            })
                            .unwrap(),
                        );
                    }
                    PolicyCall::ChooseFiles { .. }
                    | PolicyCall::Screenshot { .. }
                    | PolicyCall::Start { .. } => {
                        asked.send(incoming.connection).unwrap();
                    }
                    PolicyCall::CancelRequest { .. } | PolicyCall::CloseSession { .. } => {
                        let _ = desktop_service::answer_call(
                            &incoming.connection,
                            &portal::encode_policy_reply(PolicyReply::Accepted).unwrap(),
                        );
                    }
                    call => panic!("unexpected portal question policy call {call:?}"),
                }
            });
        let mut service = PortalService::new(policy.endpoint());
        if open.interface.as_deref() == Some(SCREENCAST_INTERFACE) {
            service
                .sessions
                .insert(SESSION.to_owned(), test_session(OWNER, true, true));
        }
        let request = service
            .handle_from(&open, Some(std::process::id()))
            .unwrap()[0]
            .body[0]
            .as_str()
            .unwrap()
            .to_owned();
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        let question = questions
            .recv_timeout(guard.saturating_duration_since(seeddesk_test_seal::hang_guard::now()))
            .expect("the portal question reached the desktop");
        let closed = service
            .handle(&close_call(OWNER, &request, REQUEST_INTERFACE))
            .unwrap();
        assert_eq!(closed[0].error_name, None);
        seeddesk_wait::ready(&question, seeddesk_wait::Interest::Ended, &|| {
            seeddesk_test_seal::hang_guard::remaining(guard)
        })
        .unwrap();
        assert!(desktop_service::connection_closed(&question));
        let answer = service
            .arrived
            .recv_timeout(guard.saturating_duration_since(seeddesk_test_seal::hang_guard::now()))
            .unwrap();
        drop(policy);
        answer.outcome
    }
}

#[cfg(test)]
#[path = "portal_dbus/notification_hub_tests.rs"]
mod notification_hub_tests;
