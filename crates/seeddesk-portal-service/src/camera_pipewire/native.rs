//! Small dynamically loaded PipeWire 1.0 public ABI. Interface calls use the
//! documented SPA callback table, because pw_core_sync/client_permissions are
//! inline C wrappers, not exported library functions. No PipeWire dev package.
use super::*;
use seeddesk_core::socket_end::{end_socket, EndOnDrop};
use seeddesk_pipewire::ffi;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    fs,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::Path,
    ptr,
    sync::OnceLock,
};
use FailureReason as R;
use FailureStage as S;

fn unavailable(stage: S, reason: R) -> CameraError {
    refused(stage, reason, CameraError::Unavailable)
}
fn incompatible(stage: S, reason: R) -> CameraError {
    refused(stage, reason, CameraError::IncompatiblePolicy)
}

const MAX_CLIENTS: usize = 128;
/// The most nodes one monitor watches. It counts watched nodes only: nodes
/// skipped by `watches_node` or by their owner, and a launch's own nodes
/// (`MAX_OWN_NODES`), take no room, so a busy sound graph cannot fill it.
const MAX_NODES: usize = 256;
/// The most nodes one launch may have on its camera connections at once.
const MAX_OWN_NODES: usize = 64;

/// Class only excludes: non-`Video/` nodes are skipped (invisible to camera connections via
/// wildcard deny), while `Video/` or classless nodes are watched.
/// Full classification happens later in `node_info`/`Graph::camera` from the node's own full
/// information.
fn watches_node(class: Option<&str>) -> bool {
    class.is_none_or(|class| class.starts_with("Video/"))
}

fn own_node_allowed(count: usize, class: Option<&str>) -> bool {
    count < MAX_OWN_NODES && camera_consumer(class)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClientKind {
    /// A camera connection: this or another launch's restricted remote.
    Managed,
    WirePlumber,
    Other,
}

/// Trust pipewire.client.access, not application.name: PipeWire freezes pipewire.* after creation
/// and announces clients only after their first property update.
fn client_kind(access: Option<&str>, name: Option<&str>) -> ClientKind {
    if access == Some(MANAGED_ACCESS) {
        ClientKind::Managed
    } else if name == Some("WirePlumber") {
        ClientKind::WirePlumber
    } else {
        ClientKind::Other
    }
}

/// A recorded client: a camera connection, or a client named as one.
struct ClientRecord {
    serial: u64,
    /// The `seeddesk-camera-…` name `open_socket` finds its own remote by.
    name: Option<String>,
    managed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NodeOwner {
    /// Made on one of this process's camera connections, which all serve one
    /// launch.
    Own,
    /// Made on another launch's camera connection.
    Managed,
    Other,
}

/// Who made a node, by the `client.id` PipeWire's `client-node` factory set
/// and the node cannot change. A client is always announced before the nodes
/// it creates, so its record is already here. One of this process's remotes
/// wins over its managed mark.
fn node_owner(
    owner: Option<u32>,
    mut own: impl Iterator<Item = u32>,
    clients: &BTreeMap<u32, ClientRecord>,
) -> NodeOwner {
    let Some(owner) = owner else {
        return NodeOwner::Other;
    };
    if own.any(|client| client == owner) {
        NodeOwner::Own
    } else if clients.get(&owner).is_some_and(|client| client.managed) {
        NodeOwner::Managed
    } else {
        NodeOwner::Other
    }
}
const MAX_PROPERTIES: usize = 128;
const MAX_PERMISSION_ENTRIES: u32 = 1024;
const ROUNDTRIP_NANOS: i64 = 5_000_000_000;
const LEGACY_POLICY_ACK: &CStr = c"seeddesk-camera-default-deny-1";

#[repr(C)]
struct ClientInfo {
    id: u32,
    change_mask: u64,
    properties: *const ffi::SpaDict,
}
#[repr(C)]
struct ClientEvents {
    version: u32,
    info: Option<unsafe extern "C" fn(*mut c_void, *const ClientInfo)>,
    permissions: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const Permission)>,
}
#[repr(C)]
struct ClientMethods {
    version: u32,
    add_listener: ffi::Callback,
    error: ffi::Callback,
    update_properties: ffi::Callback,
    get_permissions: unsafe extern "C" fn(*mut c_void, u32, u32) -> c_int,
    update_permissions: unsafe extern "C" fn(*mut c_void, u32, *const Permission) -> c_int,
}

fn library() -> Result<&'static ffi::Library, CameraError> {
    static LIBRARY: OnceLock<Result<ffi::Library, CameraError>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            let library = ffi::Library::load_detailed().map_err(|error| match error {
                ffi::LoadError::Unavailable => unavailable(S::Library, R::Unavailable),
                ffi::LoadError::MissingSymbol(_) => unavailable(S::Library, R::Abi),
            })?;
            // SAFETY: initialization accepts null arguments and runs once.
            unsafe {
                (library.init)(ptr::null_mut(), ptr::null_mut());
            }
            Ok(library)
        })
        .as_ref()
        .map_err(|e| *e)
}

fn connect_owned(
    library: &ffi::Library,
    context: *mut c_void,
    socket: EndOnDrop<UnixStream>,
    properties: *mut c_void,
) -> Result<*mut c_void, CameraError> {
    // PW 1.0.5/1.6.8 core.c may close fd or return NULL before consuming it; never reclaim the raw
    // fd on NULL (another thread may reuse it) — serialize and latch failures.
    static SETUP: std::sync::Mutex<ConnectionSetup> =
        std::sync::Mutex::new(ConnectionSetup { failed: false });
    struct Properties<'a>(&'a ffi::Library, *mut c_void);
    impl Drop for Properties<'_> {
        fn drop(&mut self) {
            if !self.1.is_null() {
                unsafe {
                    (self.0.properties_free)(self.1);
                }
            }
        }
    }
    let mut properties = Properties(library, properties);
    let protocol_ready =
        !unsafe { (library.context_find_protocol)(context, ffi::PW_PROTOCOL_NATIVE_C.as_ptr()) }
            .is_null();
    let mut setup = SETUP
        .lock()
        .map_err(|_| unavailable(S::RemoteSetup, R::OwnershipLatched))?;
    setup
        .attempt(protocol_ready, || {
            let props = properties.1;
            properties.1 = ptr::null_mut(); // core_new always takes properties
            let core = unsafe {
                (library.context_connect_fd)(context, socket.into_inner().into_raw_fd(), props, 0)
            };
            ptr::NonNull::new(core)
        })
        .map(ptr::NonNull::as_ptr)
}

// SAFETY: this is a public interface table returned by the live PW library;
// callback data, not the interface address, is passed to inline wrapper calls.
unsafe fn client_methods(client: *mut c_void) -> (&'static ClientMethods, *mut c_void) {
    let iface = unsafe { &*client.cast::<ffi::SpaInterface>() };
    (
        unsafe { &*iface.cb.funcs.cast::<ClientMethods>() },
        iface.cb.data,
    )
}
unsafe fn property<'a>(dict: *const ffi::SpaDict, key: &CStr) -> Option<&'a str> {
    unsafe { ffi::dict_value(dict, key, Some(MAX_PROPERTIES)) }
        .and_then(|value| value.to_str().ok())
        .filter(|s| s.len() <= 1024)
}

/// Only the restricted connection's pending setup may consume this fixed
/// result-zero notification. The monitor and retired setups treat it as an
/// ordinary error. Receipt alone never proves client identity or permissions.
#[derive(Default)]
struct RemoteAck {
    pending: bool,
    received: bool,
}
impl RemoteAck {
    fn pending() -> Self {
        Self {
            pending: true,
            received: false,
        }
    }
    fn notice(
        &mut self,
        failed: &mut bool,
        id: u32,
        result: c_int,
        message: Option<&CStr>,
    ) -> bool {
        if self.pending && !*failed && id == 1 && result == 0 && message == Some(LEGACY_POLICY_ACK)
        {
            self.received = true;
            true
        } else {
            *failed = true;
            self.finish();
            false
        }
    }
    fn policy(&self, failed: bool, managed: bool, property_ack: bool) -> bool {
        !failed && managed && (property_ack || self.received)
    }
    fn finish(&mut self) {
        self.pending = false;
    }
}

fn client_identity_matches(
    id: u32,
    serial: Option<u64>,
    pid: Option<u32>,
    uid: Option<u32>,
    expected: (u32, u64, u32, u32),
) -> bool {
    id == expected.0
        && serial == Some(expected.1)
        && pid == Some(expected.2)
        && uid == Some(expected.3)
}

struct Completion {
    library: &'static ffi::Library,
    loop_: *mut c_void,
    done: Option<c_int>,
    ready_seq: c_int,
    ready: bool,
    error: bool,
    remote_ack: RemoteAck,
    parent: *mut State,
    hook: ffi::SpaHook,
    notifier: Option<Arc<Notifier>>,
}
struct Client {
    library: &'static ffi::Library,
    loop_: *mut c_void,
    proxy: *mut c_void,
    hook: ffi::SpaHook,
    id: u32,
    serial: u64,
    policy: bool,
    managed: bool,
    identity: bool,
    initialized: bool,
    pid: Option<u32>,
    uid: Option<u32>,
    wildcard: Option<u32>,
    invalid_permissions: bool,
    notifier: Option<Arc<Notifier>>,
}
impl Drop for Client {
    fn drop(&mut self) {
        // A proxy unlinks its hooks before this boxed callback data is freed.
        if !self.proxy.is_null() {
            unsafe {
                (self.library.proxy_destroy)(self.proxy);
            }
        }
    }
}
struct Node {
    parent: *mut State,
    library: &'static ffi::Library,
    proxy: *mut c_void,
    hook: ffi::SpaHook,
    id: u32,
    serial: u64,
    initialized: bool,
    /// Made on one of this process's camera connections: never classified as
    /// a camera, only checked against the connection's rule.
    own: bool,
}
impl Drop for Node {
    fn drop(&mut self) {
        unsafe {
            (self.library.proxy_destroy)(self.proxy);
        }
    }
}
struct Remote {
    custody: RemoteCustody,
    client: Box<Client>,
}
struct State {
    library: &'static ffi::Library,
    loop_: *mut c_void,
    registry: *mut c_void,
    graph: Graph,
    completion: Completion,
    ready_seq: c_int,
    failed: bool,
    failure_reason: R,
    /// A node made on this launch's camera connections broke their rule.
    /// Unlike `failed`, the monitor stays healthy and keeps serving camera
    /// presence; only this launch's camera connections end.
    forbidden: bool,
    clients: BTreeMap<u32, ClientRecord>,
    nodes: BTreeMap<u32, Box<Node>>,
    /// Nodes made on this process's camera connections, outside `MAX_NODES`.
    own_nodes: BTreeMap<u32, Box<Node>>,
    wp: Option<Box<Client>>,
    remotes: BTreeMap<u64, Remote>,
    notifier: Option<Arc<Notifier>>,
}
impl State {
    fn notify(&self) {
        if let Some(notifier) = &self.notifier {
            let _ = notifier.wake();
        }
    }
    fn fail(&mut self, reason: R) {
        if !self.failed {
            self.failure_reason = reason;
        }
        self.failed = true;
        for remote in self.remotes.values() {
            remote.custody.revoke();
        }
        self.notify();
    }
    /// Ends every camera connection for this launch without failing the monitor; closing a
    /// connection makes PipeWire destroy all nodes the app created on it.
    /// Setting `forbidden` prevents the launch from opening a new connection.
    fn forbid(&mut self, reason: R) {
        let first = !self.forbidden;
        self.forbidden = true;
        for remote in std::mem::take(&mut self.remotes).into_values() {
            remote.custody.revoke();
        }
        if first {
            unavailable(S::Graph, reason);
        }
        self.notify();
    }
    fn refresh(&mut self, id: u32) {
        for remote in self.remotes.values() {
            let permission = Permission {
                id,
                permissions: self
                    .graph
                    .camera_permission(&remote.custody.grant.scope, id),
            };
            // SAFETY: loop lock protects live proxies and this state's lifetime.
            let (methods, data) = unsafe { client_methods(remote.client.proxy) };
            if unsafe { (methods.update_permissions)(data, 1, &permission) } < 0 {
                remote.custody.revoke();
                unavailable(S::Graph, R::Permissions);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ServerIdentity {
    process: seeddesk_core::process_facts::ProcessReference,
    device: u64,
    inode: u64,
}
fn verify_server(server: &ServerIdentity) -> Result<(), CameraError> {
    use seeddesk_core::{host_software::camera_policy, process_facts};
    let proc = Path::new("/proc").join(server.process.pid.to_string());
    let current = || {
        process_facts::reference(&proc, server.process.pid)
            .map_err(|_| unavailable(S::ServerGuard, R::Process))
    };
    if current()? != Some(server.process) {
        return Err(unavailable(S::ServerGuard, R::Changed));
    }
    camera_policy::verify_server_runtime(server.process.pid)
        .map_err(|error| refused_guard(S::ServerGuard, &error))?;
    if current()? != Some(server.process) {
        return Err(unavailable(S::ServerGuard, R::Changed));
    }
    Ok(())
}

type ManagerIdentity = (u32, u64, seeddesk_core::process_facts::ProcessReference);

fn verify_manager(manager: ManagerIdentity) -> Result<(), CameraError> {
    use seeddesk_core::{host_software::camera_policy, process_facts};
    let proc = Path::new("/proc").join(manager.2.pid.to_string());
    let current = || {
        process_facts::reference(&proc, manager.2.pid)
            .map_err(|_| incompatible(S::ManagerCredentials, R::Process))
    };
    if current()? != Some(manager.2) {
        return Err(incompatible(S::ManagerCredentials, R::Changed));
    }
    camera_policy::verify_runtime(manager.2.pid)
        .map_err(|error| refused_guard(S::ManagerGuard, &error))?;
    if current()? != Some(manager.2) {
        return Err(incompatible(S::ManagerCredentials, R::Changed));
    }
    Ok(())
}

fn verified_socket(
    runtime: &Path,
    expected: Option<&ServerIdentity>,
) -> Result<(EndOnDrop<UnixStream>, ServerIdentity), CameraError> {
    use seeddesk_core::process_facts;
    let deadline =
        bootstrap::CLOCK.deadline(std::time::Duration::from_nanos(ROUNDTRIP_NANOS as u64));
    let directory = fs::metadata(runtime).map_err(|_| unavailable(S::Runtime, R::Directory))?;
    let uid = unsafe { libc::geteuid() };
    if !directory.is_dir() || directory.uid() != uid || directory.mode() & 0o077 != 0 {
        return Err(unavailable(S::Runtime, R::Directory));
    }
    let socket = EndOnDrop::new(
        seeddesk_core::unix_socket::connect_until(
            &runtime.join("pipewire-0"),
            bootstrap::CLOCK,
            deadline,
            None,
        )
        .map_err(|_| unavailable(S::SocketPeer, R::Connect))?,
    );
    let mut credentials = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt writes exactly a ucred into the supplied live object.
    if unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    } != 0
        || size as usize != std::mem::size_of::<libc::ucred>()
        || credentials.pid <= 0
        || credentials.uid != uid
    {
        return Err(unavailable(S::SocketPeer, R::Credentials));
    }
    // SO_PEERCRED records the listener's creator under socket activation. It
    // remains account/creator provenance; only a reply's kernel sender may be
    // authenticated as the actual PipeWire daemon on this same connection.
    let creator_pid = credentials.pid as u32;
    let creator_root = Path::new("/proc").join(creator_pid.to_string());
    let creator_receipt = SocketPeerReceipt {
        pid: creator_pid,
        start_ticks: None,
    };
    let creator = process_facts::reference(&creator_root, creator_pid)
        .map_err(|_| creator_receipt.unavailable(R::ProcessReference))?
        .ok_or_else(|| creator_receipt.unavailable(R::ProcessGone))?;
    let identity =
        bootstrap::authenticate(&socket, uid, &bootstrap::CLOCK.until(deadline), |sender| {
            verify_sender(sender.pid, uid, expected)
        })?;
    if process_facts::reference(&creator_root, creator_pid)
        .map_err(|_| creator_receipt.unavailable(R::ProcessReference))?
        != Some(creator)
        || process_facts::reference(
            &Path::new("/proc").join(identity.process.pid.to_string()),
            identity.process.pid,
        )
        .map_err(|_| unavailable(S::SocketPeer, R::ProcessReference))?
            != Some(identity.process)
    {
        return Err(unavailable(S::SocketPeer, R::Changed));
    }
    Ok((socket, identity))
}

fn verify_sender(
    pid: u32,
    uid: u32,
    expected: Option<&ServerIdentity>,
) -> Result<ServerIdentity, CameraError> {
    use seeddesk_core::process_facts::{self, ProcessObservation};
    let process_root = Path::new("/proc").join(pid.to_string());
    let mut receipt = SocketPeerReceipt {
        pid,
        start_ticks: None,
    };
    let process = process_facts::reference(&process_root, pid)
        .map_err(|_| receipt.unavailable(R::ProcessReference))?
        .ok_or_else(|| receipt.unavailable(R::ProcessGone))?;
    receipt.start_ticks = Some(process.start_ticks);
    let path = seeddesk_core::system_executables::resolved_system_executable(
        "/usr/bin/pipewire",
        "host PipeWire server",
    )
    .map_err(|_| receipt.unavailable(R::InstalledExecutable))?;
    let installed = fs::metadata(path).map_err(|_| receipt.unavailable(R::InstalledExecutable))?;
    let executable = match process_facts::inspect(Path::new("/proc"), uid, process) {
        ProcessObservation::Gone => return Err(receipt.unavailable(R::ProcessGone)),
        ProcessObservation::Unavailable => return Err(receipt.unavailable(R::ProcessUnavailable)),
        ProcessObservation::Present {
            executable: None, ..
        } => return Err(receipt.unavailable(R::ProcessExecutableMissing)),
        ProcessObservation::Present {
            executable: Some(executable),
            ..
        } => executable,
    };
    if (executable.device, executable.inode) != (installed.dev(), installed.ino()) {
        return Err(receipt.unavailable(R::Executable));
    }
    for (entry, reason) in [
        ("root", R::PeerRoot),
        ("ns/user", R::UserNamespace),
        ("ns/pid", R::PidNamespace),
    ] {
        let peer =
            fs::metadata(process_root.join(entry)).map_err(|_| receipt.unavailable(reason))?;
        let own = fs::metadata(Path::new("/proc/self").join(entry))
            .map_err(|_| receipt.unavailable(reason))?;
        if (peer.dev(), peer.ino()) != (own.dev(), own.ino()) {
            return Err(receipt.unavailable(reason));
        }
    }
    let identity = ServerIdentity {
        process,
        device: executable.device,
        inode: executable.inode,
    };
    if expected.is_some_and(|expected| expected != &identity)
        || process_facts::reference(&process_root, pid)
            .map_err(|_| receipt.unavailable(R::ProcessReference))?
            != Some(process)
    {
        return Err(receipt.unavailable(R::Changed));
    }
    Ok(identity)
}

pub struct Native {
    library: &'static ffi::Library,
    loop_: *mut c_void,
    context: *mut c_void,
    core: *mut c_void,
    state: Box<State>,
    registry_hook: Box<ffi::SpaHook>,
    runtime: std::path::PathBuf,
    server: ServerIdentity,
    manager_shutdown: EndOnDrop<OwnedFd>,
}
// SAFETY: the thread-loop lock protects all callbacks and state. The API requires
// &mut self for every mutation, and destruction stops/joins the callback thread.
unsafe impl Send for Native {}

impl Native {
    pub fn start(runtime: &Path, notifier: Option<Arc<Notifier>>) -> Result<Self, CameraError> {
        let (socket, server) = verified_socket(runtime, None)?;
        // Authenticate startup/configuration before graph-provided identities
        // and managed-policy ACKs become evidence.
        verify_server(&server)?;
        let manager_shutdown = EndOnDrop::new(OwnedFd::from(
            socket
                .try_clone()
                .map_err(|_| unavailable(S::Runtime, R::Create))?,
        ));
        let library = library()?;
        let loop_ = unsafe { (library.thread_loop_new)(c"seeddesk-camera".as_ptr(), ptr::null()) };
        if loop_.is_null() {
            return Err(unavailable(S::Runtime, R::Create));
        }
        let context = unsafe {
            (library.context_new)((library.thread_loop_get_loop)(loop_), ptr::null_mut(), 0)
        };
        if context.is_null() {
            unsafe {
                (library.thread_loop_destroy)(loop_);
            }
            return Err(unavailable(S::Runtime, R::Create));
        }
        let mut native = Self {
            library,
            loop_,
            context,
            core: ptr::null_mut(),
            registry_hook: Box::default(),
            runtime: runtime.to_owned(),
            server,
            manager_shutdown,
            state: Box::new(State {
                library,
                loop_,
                registry: ptr::null_mut(),
                graph: Graph::new(0),
                completion: Completion {
                    library,
                    loop_,
                    done: None,
                    ready_seq: -1,
                    ready: false,
                    error: false,
                    remote_ack: RemoteAck::default(),
                    parent: ptr::null_mut(),
                    hook: ffi::SpaHook::empty(),
                    notifier: notifier.clone(),
                },
                ready_seq: -1,
                failed: false,
                failure_reason: R::Unavailable,
                forbidden: false,
                clients: BTreeMap::new(),
                nodes: BTreeMap::new(),
                own_nodes: BTreeMap::new(),
                wp: None,
                remotes: BTreeMap::new(),
                notifier,
            }),
        };
        let props = unsafe {
            (library.properties_new_string)(
                c"application.name=\"SeedDesk Camera manager\" media.category=Manager pipewire.protocol=\"PipeWire:Protocol:Native\"".as_ptr(),
            )
        };
        if props.is_null() {
            return Err(unavailable(S::Runtime, R::Create));
        }
        native.core = connect_owned(library, context, socket, props)?;
        let completion = &mut native.state.completion as *mut Completion;
        unsafe {
            (library.proxy_add_object_listener)(
                native.core,
                &mut native.state.completion.hook,
                (&CORE_EVENTS as *const ffi::CoreEvents).cast(),
                completion.cast(),
            );
        }
        native.state.registry = unsafe { ffi::core_get_registry(native.core) };
        if native.state.registry.is_null() {
            return Err(unavailable(S::InitialSync, R::Bind));
        }
        let state = &mut *native.state as *mut State;
        native.state.completion.parent = state;
        unsafe {
            (library.proxy_add_object_listener)(
                native.state.registry,
                &mut *native.registry_hook,
                (&REGISTRY_EVENTS as *const ffi::RegistryEvents).cast(),
                state.cast(),
            );
        }
        native.state.ready_seq = unsafe { ffi::core_sync(native.core, ffi::PW_ID_CORE, 0) };
        native.state.completion.ready_seq = native.state.ready_seq;
        if native.state.ready_seq < 0 || unsafe { (library.thread_loop_start)(loop_) } < 0 {
            return Err(unavailable(S::InitialSync, R::Create));
        }
        Ok(native)
    }
    fn locked<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> T {
        unsafe {
            (self.library.thread_loop_lock)(self.loop_);
        }
        struct Unlock(&'static ffi::Library, *mut c_void);
        impl Drop for Unlock {
            fn drop(&mut self) {
                unsafe {
                    (self.0.thread_loop_unlock)(self.1);
                }
            }
        }
        let _unlock = Unlock(self.library, self.loop_);
        body(self)
    }
    pub fn set_notifier(&mut self, notifier: Arc<Notifier>) {
        self.locked(|this| {
            this.state.notifier = Some(notifier.clone());
            this.state.completion.notifier = Some(notifier.clone());
            if let Some(wp) = &mut this.state.wp {
                wp.notifier = Some(notifier);
            }
            this.state.notify();
        });
    }
    pub fn failed(&self) -> bool {
        unsafe {
            (self.library.thread_loop_lock)(self.loop_);
        }
        let failed = self.state.failed || self.state.completion.error;
        let stage = if self.state.completion.ready {
            S::Graph
        } else {
            S::InitialSync
        };
        let reason = self.state.failure_reason;
        unsafe {
            (self.library.thread_loop_unlock)(self.loop_);
        }
        if failed {
            unavailable(stage, reason);
        }
        failed
    }
    pub fn forbidden(&self) -> bool {
        unsafe {
            (self.library.thread_loop_lock)(self.loop_);
        }
        let forbidden = self.state.forbidden;
        unsafe {
            (self.library.thread_loop_unlock)(self.loop_);
        }
        forbidden
    }
    pub fn snapshot(&mut self) -> Result<CameraSnapshot, CameraError> {
        let initial = self.locked(|this| {
            this.discovery_ready()?;
            if this.state.graph.epoch == 0 {
                this.manager_identity().map(Some)
            } else {
                Ok(None)
            }
        })?;
        if let Some(manager) = initial {
            verify_manager(manager)?;
        }
        let snapshot = self.locked(|this| {
            this.discovery_ready()?;
            if let Some(manager) = initial {
                if this.manager_identity()? != manager {
                    return Err(unavailable(S::ManagerCredentials, R::Changed));
                }
                this.establish_epoch(manager)?;
            }
            Ok(this.state.graph.snapshot())
        })?;
        record_progress(Progress::snapshot(!snapshot.cameras.is_empty()));
        Ok(snapshot)
    }
    fn discovery_ready(&self) -> Result<(), CameraError> {
        if self.state.failed || self.state.completion.error {
            return Err(unavailable(
                if self.state.completion.ready {
                    S::Graph
                } else {
                    S::InitialSync
                },
                self.state.failure_reason,
            ));
        }
        if !self.state.completion.ready
            || (self.state.graph.epoch == 0
                && self.state.nodes.values().any(|node| !node.initialized))
        {
            record_progress(Progress::pending_initial(self.state.completion.ready));
            return Err(CameraError::Connecting);
        }
        match &self.state.wp {
            None => Err(unavailable(S::ManagerCredentials, R::MissingManager)),
            Some(wp) => manager_ready(wp.initialized, wp.pid, wp.uid, wp.serial, unsafe {
                libc::geteuid()
            }),
        }
    }
    pub fn epoch(&mut self) -> u64 {
        self.locked(|this| this.state.graph.epoch)
    }
    fn establish_epoch(&mut self, wp: ManagerIdentity) -> Result<(), CameraError> {
        let epoch = host_epoch([
            u64::from(self.server.process.pid),
            self.server.process.start_ticks,
            u64::from(wp.2.pid),
            wp.2.start_ticks,
            wp.1,
        ]);
        if self.state.graph.epoch != 0 && self.state.graph.epoch != epoch {
            self.state.fail(R::Changed);
            return Err(unavailable(S::Graph, R::Changed));
        }
        self.state.graph.set_epoch(epoch);
        Ok(())
    }
    fn deadline(&self) -> Result<libc::timespec, CameraError> {
        let mut deadline = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if unsafe {
            (self.library.thread_loop_get_time)(self.loop_, &mut deadline, ROUNDTRIP_NANOS)
        } < 0
        {
            return Err(unavailable(S::RemoteSetup, R::Create));
        }
        Ok(deadline)
    }
    fn wait_for(
        &mut self,
        deadline: &libc::timespec,
        condition: impl Fn(&Self) -> bool,
    ) -> Result<(), CameraError> {
        while !condition(self) {
            if self.state.failed || self.state.completion.error {
                return Err(unavailable(S::Graph, self.state.failure_reason));
            }
            if unsafe { (self.library.thread_loop_timed_wait_full)(self.loop_, deadline) } < 0 {
                return Err(unavailable(S::RemoteSetup, R::Timeout));
            }
        }
        Ok(())
    }
    fn sync(&mut self, deadline: &libc::timespec) -> Result<(), CameraError> {
        let seq = unsafe { ffi::core_sync(self.core, ffi::PW_ID_CORE, 0) };
        if seq < 0 {
            return Err(unavailable(S::RemoteSetup, R::Barrier));
        }
        self.wait_for(deadline, |this| this.state.completion.done == Some(seq))
    }
    fn manager_identity(&self) -> Result<ManagerIdentity, CameraError> {
        use seeddesk_core::process_facts;
        let wp = self
            .state
            .wp
            .as_ref()
            .ok_or_else(|| incompatible(S::ManagerCredentials, R::Credentials))?;
        let pid = wp
            .pid
            .ok_or_else(|| incompatible(S::ManagerCredentials, R::Credentials))?;
        if wp.uid != Some(unsafe { libc::geteuid() }) || wp.serial == 0 {
            return Err(incompatible(S::ManagerCredentials, R::Credentials));
        }
        let process_root = Path::new("/proc").join(pid.to_string());
        let process = process_facts::reference(&process_root, pid)
            .map_err(|_| incompatible(S::ManagerCredentials, R::Process))?
            .ok_or_else(|| incompatible(S::ManagerCredentials, R::Credentials))?;
        Ok((wp.id, wp.serial, process))
    }
    fn check_server(&mut self) -> Result<(), CameraError> {
        use seeddesk_core::process_facts::{self, ProcessObservation};
        let matches = matches!(
            process_facts::inspect(Path::new("/proc"), unsafe { libc::geteuid() }, self.server.process),
            ProcessObservation::Present { executable: Some(executable), .. }
                if (executable.device, executable.inode) == (self.server.device, self.server.inode)
        );
        if !matches {
            self.state.fail(R::Changed);
            return Err(unavailable(S::Graph, R::Changed));
        }
        Ok(())
    }
    pub fn open_remote(&mut self, grant: CameraGrant) -> Result<CameraRemote, CameraError> {
        let manager = self.locked(|this| {
            let deadline = this.deadline()?;
            this.sync(&deadline)?;
            this.manager_identity()
        })?;
        // Host probes run off the native loop lock: existing remotes continue
        // receiving hotplug and permission withdrawal while another open waits.
        if let Err(error) = verify_server(&self.server).and_then(|()| verify_manager(manager)) {
            self.locked(|this| this.state.fail(R::Changed));
            return Err(error);
        }
        self.locked(|this| {
            if this.state.forbidden {
                return Err(unavailable(S::Graph, R::RemoteNode));
            }
            this.state.graph.validate(&grant)?;
            if this.state.remotes.len() == MAX_REMOTES {
                return Err(CameraError::Capacity);
            }
            Ok(())
        })?;
        let (socket, _) = verified_socket(&self.runtime, Some(&self.server))?;
        self.locked(|this| this.open_locked(grant, manager, socket))
    }
    fn open_locked(
        &mut self,
        grant: CameraGrant,
        manager: ManagerIdentity,
        socket: EndOnDrop<UnixStream>,
    ) -> Result<CameraRemote, CameraError> {
        let deadline = self.deadline()?;
        self.sync(&deadline)?;
        let wp = self.manager_identity()?;
        if wp != manager {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        self.establish_epoch(wp)?;
        self.state.graph.validate(&grant)?;
        if self.state.remotes.len() == MAX_REMOTES {
            return Err(CameraError::Capacity);
        }
        let marker = format!("seeddesk-camera-{}", uuid::Uuid::new_v4());
        let props = CString::new(format!(
            "application.name={marker} pipewire.client.access={MANAGED_ACCESS} pipewire.protocol=\"PipeWire:Protocol:Native\""
        ))
        .map_err(|_| CameraError::InvalidGrant)?;
        // Policy verification may run a bounded version probe; the socket
        // preparation has its own watchdog and starts only after verification.
        self.open_socket(grant, marker, props, self.deadline()?, wp, socket)
    }
    fn open_socket(
        &mut self,
        grant: CameraGrant,
        marker: String,
        props: CString,
        deadline: libc::timespec,
        wp: ManagerIdentity,
        socket: EndOnDrop<UnixStream>,
    ) -> Result<CameraRemote, CameraError> {
        let shutdown = EndOnDrop::new(OwnedFd::from(
            socket
                .try_clone()
                .map_err(|_| unavailable(S::RemoteSetup, R::Handoff))?,
        ));
        let properties = unsafe { (self.library.properties_new_string)(props.as_ptr()) };
        if properties.is_null() {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        let core = connect_owned(self.library, self.context, socket, properties)?;
        struct CoreGuard(&'static ffi::Library, *mut c_void);
        impl Drop for CoreGuard {
            fn drop(&mut self) {
                unsafe {
                    (self.0.core_disconnect)(self.1);
                }
            }
        }
        let mut completion = Box::new(Completion {
            library: self.library,
            loop_: self.loop_,
            done: None,
            ready_seq: -1,
            ready: false,
            error: false,
            remote_ack: RemoteAck::pending(),
            parent: ptr::null_mut(),
            hook: ffi::SpaHook::empty(),
            notifier: None,
        });
        let _core_guard = CoreGuard(self.library, core);
        let completion_ptr = &mut *completion as *mut Completion;
        unsafe {
            (self.library.proxy_add_object_listener)(
                core,
                &mut completion.hook,
                (&CORE_EVENTS as *const ffi::CoreEvents).cast(),
                completion_ptr.cast(),
            );
        }
        self.wait_for(&deadline, |this| {
            this.state
                .clients
                .values()
                .any(|client| client.name.as_deref() == Some(&marker))
        })?;
        let (id, serial) = self
            .state
            .clients
            .iter()
            .find_map(|(id, client)| {
                (client.name.as_deref() == Some(&marker)).then_some((*id, client.serial))
            })
            .ok_or_else(|| unavailable(S::RemoteSetup, R::Handoff))?;
        let proxy = unsafe {
            ffi::registry_bind(
                self.state.registry,
                id,
                ffi::PW_TYPE_INTERFACE_CLIENT_C.as_ptr(),
                ffi::PW_VERSION_CLIENT,
            )
        };
        if proxy.is_null() {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        let mut client = Box::new(Client {
            library: self.library,
            loop_: self.loop_,
            proxy,
            hook: ffi::SpaHook::empty(),
            id,
            serial,
            policy: false,
            managed: false,
            identity: false,
            initialized: false,
            pid: None,
            uid: None,
            wildcard: None,
            invalid_permissions: false,
            notifier: None,
        });
        let client_ptr = &mut *client as *mut Client;
        unsafe {
            (self.library.proxy_add_object_listener)(
                proxy,
                &mut client.hook,
                (&CLIENT_EVENTS as *const ClientEvents).cast(),
                client_ptr.cast(),
            );
        }
        self.wait_for(&deadline, |_| {
            // These borrows end before wait_for releases the loop lock and
            // permits native callbacks to update either boxed object.
            let completion = unsafe { &*completion_ptr };
            let client = unsafe { &*client_ptr };
            completion.error
                || (completion
                    .remote_ack
                    .policy(completion.error, client.managed, client.policy)
                    && client.identity)
        })
        .map_err(|_| incompatible(S::DefaultDenyAck, R::Ack))?;
        completion.remote_ack.finish();
        if completion.error {
            return Err(incompatible(S::DefaultDenyAck, R::Ack));
        }
        let (methods, data) = unsafe { client_methods(proxy) };
        if unsafe { (methods.get_permissions)(data, 0, MAX_PERMISSION_ENTRIES) } < 0 {
            return Err(unavailable(S::DefaultDenyAck, R::Permissions));
        }
        self.sync(&deadline)?;
        check_policy(
            completion
                .remote_ack
                .policy(completion.error, client.managed, client.policy),
            client.identity,
            client.wildcard,
            client.invalid_permissions,
        )?;
        if self.manager_identity()? != wp {
            return Err(incompatible(S::ManagerCredentials, R::Changed));
        }
        self.check_server()?;
        let deadline = self.deadline()?;
        // A hotplug can arrive while either connection crosses its barrier.
        // Reconcile the same snapshot again before handoff; pending remotes are
        // deliberately absent from the issued-lease table until fully proven.
        let mut synchronized = false;
        let mut previous = Vec::new();
        for _ in 0..8 {
            self.state.graph.validate(&grant)?;
            let snapshot = self.state.graph.snapshot();
            let permissions = self.state.graph.permissions(&grant, id);
            let update = replace_permissions(&previous, &permissions);
            if unsafe { (methods.update_permissions)(data, update.len() as u32, update.as_ptr()) }
                < 0
            {
                return Err(unavailable(S::RemoteSetup, R::Handoff));
            }
            previous = permissions.clone();
            self.sync(&deadline)?;
            let seq = unsafe { ffi::core_sync(core, ffi::PW_ID_CORE, 0) };
            if seq < 0 {
                return Err(unavailable(S::RemoteSetup, R::Handoff));
            }
            self.wait_for(&deadline, |_| unsafe {
                (*completion_ptr).done == Some(seq) || (*completion_ptr).error
            })?;
            if completion.error {
                return Err(unavailable(S::RemoteSetup, R::Handoff));
            }
            self.state.graph.validate(&grant)?;
            if self
                .state
                .graph
                .matches_barrier(&snapshot, &permissions, &grant, id)
            {
                synchronized = true;
                break;
            }
        }
        if !synchronized {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        self.check_server()?;
        if self.manager_identity()? != wp {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        if self.state.failed
            || self
                .state
                .wp
                .as_ref()
                .is_none_or(|current| (current.id, current.serial) != (wp.0, wp.1))
            || !self
                .state
                .clients
                .get(&id)
                .is_some_and(|current| current.serial == client.serial)
        {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        // The waits above release the loop lock, so the launch may have broken
        // the rule on an earlier connection meanwhile; the new socket then
        // ends here unissued.
        if self.state.forbidden {
            return Err(unavailable(S::Graph, R::RemoteNode));
        }
        static LEASE_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let lease = LEASE_IDS
            .try_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |id| id.checked_add(1),
            )
            .map_err(|_| CameraError::Capacity)?;
        let broker_shutdown = shutdown
            .try_clone()
            .map_err(|_| unavailable(S::RemoteSetup, R::Handoff))?;
        let raw = unsafe { (self.library.core_steal_fd)(core) };
        if raw < 0 {
            return Err(unavailable(S::RemoteSetup, R::Handoff));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        self.state.remotes.insert(
            lease,
            Remote {
                custody: RemoteCustody { grant, shutdown },
                client,
            },
        );
        // Core disconnect unlinks its hooks while their data is still alive.
        drop(_core_guard);
        Ok(CameraRemote {
            fd,
            shutdown: broker_shutdown,
            lease,
            epoch: self.state.graph.epoch,
        })
    }
    pub fn revoke(&mut self, matches: impl Fn(&CameraGrant, u64) -> bool) {
        self.locked(|this| {
            let ids = this
                .state
                .remotes
                .iter()
                .filter_map(|(id, remote)| matches(&remote.custody.grant, *id).then_some(*id))
                .collect::<Vec<_>>();
            for id in ids {
                if let Some(remote) = this.state.remotes.remove(&id) {
                    remote.custody.revoke();
                }
            }
        });
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        // Joining precedes freeing any callback data/hooks. Shutdown, not close,
        // ends every endpoint even when a concurrent child inherited copies.
        unsafe {
            (self.library.thread_loop_stop)(self.loop_);
        }
        end_socket(&*self.manager_shutdown);
        for remote in self.state.remotes.values() {
            remote.custody.revoke();
        }
        self.state.remotes.clear();
        self.state.wp.take();
        self.state.nodes.clear();
        self.state.own_nodes.clear();
        if !self.state.registry.is_null() {
            unsafe {
                (self.library.proxy_destroy)(self.state.registry);
            }
            self.state.registry = ptr::null_mut();
        }
        if !self.core.is_null() {
            unsafe {
                (self.library.core_disconnect)(self.core);
            }
        }
        unsafe {
            (self.library.context_destroy)(self.context);
            (self.library.thread_loop_destroy)(self.loop_);
        }
    }
}

unsafe extern "C" fn done(data: *mut c_void, _id: u32, seq: c_int) {
    let state = unsafe { &mut *data.cast::<Completion>() };
    state.done = Some(seq);
    if state.ready_seq == seq {
        state.ready = true;
        if let Some(notifier) = &state.notifier {
            let _ = notifier.wake();
        }
    }
    unsafe {
        (state.library.thread_loop_signal)(state.loop_, false);
    }
}
unsafe extern "C" fn error(
    data: *mut c_void,
    id: u32,
    _seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    let state = unsafe { &mut *data.cast::<Completion>() };
    // WP 0.4.17 has send_error, but no client:update_properties. The installed
    // adapter sends only this result-zero notice after deny + Core.sync. Both
    // audited PW versions forward it to this client's Client1 without teardown.
    let message = if message.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(message) })
    };
    if state.remote_ack.notice(&mut state.error, id, res, message) {
        unsafe {
            (state.library.thread_loop_signal)(state.loop_, false);
        }
        return;
    }
    if let Some(notifier) = &state.notifier {
        let _ = notifier.wake();
    }
    let (library, loop_, parent) = (state.library, state.loop_, state.parent);
    if !parent.is_null() {
        unsafe {
            (*parent).fail(R::CoreError);
        }
    }
    unsafe {
        (library.thread_loop_signal)(loop_, false);
    }
}
static CORE_EVENTS: ffi::CoreEvents = ffi::CoreEvents {
    version: ffi::PW_VERSION_CORE_EVENTS,
    info: None,
    done: Some(done),
    ping: None,
    error: Some(error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
};

unsafe extern "C" fn global(
    data: *mut c_void,
    id: u32,
    _permissions: u32,
    kind: *const c_char,
    _version: u32,
    props: *const ffi::SpaDict,
) {
    let state = unsafe { &mut *data.cast::<State>() };
    if kind.is_null() || state.failed {
        return;
    }
    let kind = unsafe { CStr::from_ptr(kind) };
    let serial = unsafe { property(props, c"object.serial") }
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if kind == ffi::PW_TYPE_INTERFACE_NODE_C {
        unsafe { global_node(state, data, id, serial, props) };
    } else if kind == c"PipeWire:Interface:Factory"
        && unsafe { property(props, c"factory.name") } == Some("client-node")
    {
        state.graph.factory = Some(id);
    } else if kind == ffi::PW_TYPE_INTERFACE_CLIENT_C {
        // The camera mark is read first and decides alone, whatever the
        // client's name (see `client_kind`).
        let access = unsafe { property(props, c"pipewire.client.access") };
        let name = unsafe { property(props, c"application.name") };
        let kind = client_kind(access, name);
        if kind == ClientKind::WirePlumber {
            if state.wp.as_ref().is_some_and(|old| old.id != id) {
                state.fail(R::Changed);
            }
            let proxy = unsafe {
                ffi::registry_bind(
                    state.registry,
                    id,
                    ffi::PW_TYPE_INTERFACE_CLIENT_C.as_ptr(),
                    ffi::PW_VERSION_CLIENT,
                )
            };
            if proxy.is_null() {
                state.fail(R::Bind);
            } else {
                let mut client = Box::new(Client {
                    library: state.library,
                    loop_: state.loop_,
                    proxy,
                    hook: ffi::SpaHook::empty(),
                    id,
                    serial,
                    policy: false,
                    managed: false,
                    identity: false,
                    initialized: false,
                    pid: None,
                    uid: None,
                    wildcard: None,
                    invalid_permissions: false,
                    notifier: state.notifier.clone(),
                });
                let client_ptr = &mut *client as *mut Client;
                unsafe {
                    (state.library.proxy_add_object_listener)(
                        proxy,
                        &mut client.hook,
                        (&CLIENT_EVENTS as *const ClientEvents).cast(),
                        client_ptr.cast(),
                    );
                }
                state.wp = Some(client);
            }
        } else {
            let managed = kind == ClientKind::Managed;
            let name = name.filter(|name| name.starts_with("seeddesk-camera-"));
            if managed || name.is_some() {
                if state.clients.len() == MAX_CLIENTS {
                    state.fail(R::Capacity);
                } else {
                    state.clients.insert(
                        id,
                        ClientRecord {
                            serial,
                            name: name.map(str::to_owned),
                            managed,
                        },
                    );
                }
            }
        }
    }
    unsafe {
        (state.library.thread_loop_signal)(state.loop_, false);
    }
}
/// One node announcement. The owner decides first, before any class skip or
/// capacity test: nodes of another launch's camera connection are never
/// watched, and this launch's own nodes are always bound, whatever their
/// class, so a later class change is seen. Only then may the registry class
/// exclude a node (`watches_node`). The full node-info event remains the
/// classification authority: registry properties alone could be stale after
/// a node changed its role, so the node's own information alone decides what
/// is a camera.
unsafe fn global_node(
    state: &mut State,
    data: *mut c_void,
    id: u32,
    serial: u64,
    props: *const ffi::SpaDict,
) {
    let owner = unsafe { property(props, c"client.id") }.and_then(|s| s.parse::<u32>().ok());
    let class = unsafe { property(props, c"media.class") };
    let own = match node_owner(
        owner,
        state.remotes.values().map(|remote| remote.client.id),
        &state.clients,
    ) {
        NodeOwner::Managed => return,
        NodeOwner::Own => {
            if !own_node_allowed(state.own_nodes.len(), class) {
                state.forbid(R::RemoteNode);
                return;
            }
            true
        }
        NodeOwner::Other => {
            if !watches_node(class) {
                return;
            }
            if state.nodes.len() == MAX_NODES {
                state.fail(R::Capacity);
                return;
            }
            false
        }
    };
    let proxy = unsafe {
        ffi::registry_bind(
            state.registry,
            id,
            ffi::PW_TYPE_INTERFACE_NODE_C.as_ptr(),
            ffi::PW_VERSION_NODE,
        )
    };
    if proxy.is_null() {
        if own {
            state.forbid(R::RemoteNode);
        } else {
            state.fail(R::Bind);
        }
        return;
    }
    let mut node = Box::new(Node {
        parent: data.cast(),
        library: state.library,
        proxy,
        hook: ffi::SpaHook::empty(),
        id,
        serial,
        initialized: false,
        own,
    });
    let node_ptr = &mut *node as *mut Node;
    unsafe {
        (state.library.proxy_add_object_listener)(
            proxy,
            &mut node.hook,
            (&NODE_EVENTS as *const ffi::NodeEvents).cast(),
            node_ptr.cast(),
        );
    }
    if own {
        state.own_nodes.insert(id, node);
    } else {
        state.nodes.insert(id, node);
    }
}
unsafe extern "C" fn remove(data: *mut c_void, id: u32) {
    let state = unsafe { &mut *data.cast::<State>() };
    let presence_change = state.graph.epoch == 0 || state.graph.cameras.contains_key(&id);
    if state.wp.as_ref().is_some_and(|wp| wp.id == id) || state.graph.factory == Some(id) {
        state.fail(R::Changed);
    }
    state.clients.remove(&id);
    state.nodes.remove(&id);
    state.own_nodes.remove(&id);
    if state.graph.cameras.remove(&id).is_some() {
        state.refresh(id);
    }
    let leases = state
        .remotes
        .iter()
        .filter_map(|(lease, remote)| (remote.client.id == id).then_some(*lease))
        .collect::<Vec<_>>();
    for lease in leases {
        if let Some(remote) = state.remotes.remove(&lease) {
            remote.custody.revoke();
        }
    }
    unsafe {
        (state.library.thread_loop_signal)(state.loop_, false);
    }
    if presence_change {
        state.notify();
    }
}
static REGISTRY_EVENTS: ffi::RegistryEvents = ffi::RegistryEvents {
    version: ffi::PW_VERSION_REGISTRY_EVENTS,
    global: Some(global),
    global_remove: Some(remove),
};

unsafe extern "C" fn node_info(data: *mut c_void, info: *const ffi::PwNodeInfo) {
    if info.is_null() {
        return;
    }
    let node = unsafe { &mut *data.cast::<Node>() };
    let info = unsafe { &*info };
    if info.change_mask & ffi::PW_NODE_CHANGE_MASK_PROPS == 0 {
        return;
    }
    let first_info = !node.initialized;
    node.initialized = true;
    let (parent, id, node_serial, own) = (node.parent, node.id, node.serial, node.own);
    let state = unsafe { &mut *parent };
    if state.failed || info.id != id {
        return;
    }
    let class = unsafe { property(info.props, c"media.class") };
    let serial =
        unsafe { property(info.props, c"object.serial") }.and_then(|s| s.parse::<u64>().ok());
    if own {
        // Own nodes never classify as cameras or fail the monitor.
        // Because a client can rewrite its node's `object.serial`, a serial mismatch or
        // non-video-capture class ends only this launch's camera use.
        if serial != Some(node_serial) || !camera_consumer(class) {
            state.forbid(R::RemoteNode);
        }
        unsafe {
            (state.library.thread_loop_signal)(state.loop_, false);
        }
        return;
    }
    let previous = state.graph.cameras.get(&id).copied();
    let class = class.unwrap_or("");
    let role = unsafe { property(info.props, c"media.role") }.unwrap_or("");
    // Second guard: a node whose own information names a camera connection
    // as its owner is never a camera.
    let owner_managed = unsafe { property(info.props, c"client.id") }
        .and_then(|s| s.parse::<u32>().ok())
        .and_then(|owner| state.clients.get(&owner))
        .is_some_and(|client| client.managed);
    if serial != Some(node_serial) {
        state.fail(R::Serial);
    } else if state
        .graph
        .camera(id, node_serial, class, role, owner_managed)
        .is_err()
    {
        state.fail(R::Capacity);
    }
    state.refresh(id);
    if (first_info && state.graph.epoch == 0) || previous != state.graph.cameras.get(&id).copied() {
        state.notify();
    }
    unsafe {
        (state.library.thread_loop_signal)(state.loop_, false);
    }
}
static NODE_EVENTS: ffi::NodeEvents = ffi::NodeEvents {
    version: ffi::PW_VERSION_NODE_EVENTS,
    info: Some(node_info),
    param: None,
};

unsafe extern "C" fn client_info(data: *mut c_void, info: *const ClientInfo) {
    if info.is_null() {
        return;
    }
    let client = unsafe { &mut *data.cast::<Client>() };
    client.initialized = true;
    let props = unsafe { (*info).properties };
    let ack_key = CString::new(POLICY_ACK_KEY).expect("fixed camera ACK has no nul");
    let policy = unsafe { property(props, &ack_key) };
    let marker = unsafe { property(props, c"pipewire.client.access") };
    let pid = unsafe { property(props, c"pipewire.sec.pid") }.and_then(|s| s.parse::<u32>().ok());
    let uid = unsafe { property(props, c"pipewire.sec.uid") }.and_then(|s| s.parse::<u32>().ok());
    client.pid = pid;
    client.uid = uid;
    client.policy = policy == Some(POLICY_ACK_VALUE);
    client.managed = marker == Some(MANAGED_ACCESS);
    let serial = unsafe { property(props, c"object.serial") }.and_then(|s| s.parse::<u64>().ok());
    client.identity = client_identity_matches(
        unsafe { (*info).id },
        serial,
        pid,
        uid,
        (client.id, client.serial, std::process::id(), unsafe {
            libc::geteuid()
        }),
    );
    if let Some(notifier) = &client.notifier {
        let _ = notifier.wake();
    }
    unsafe {
        (client.library.thread_loop_signal)(client.loop_, false);
    }
}
unsafe extern "C" fn client_permissions(
    data: *mut c_void,
    index: u32,
    count: u32,
    permissions: *const Permission,
) {
    let client = unsafe { &mut *data.cast::<Client>() };
    if index != 0 || count > MAX_PERMISSION_ENTRIES || (count > 0 && permissions.is_null()) {
        client.invalid_permissions = true;
    } else {
        for i in 0..count as usize {
            let permission = unsafe { &*permissions.add(i) };
            if permission.id == ID_ANY {
                client.wildcard = Some(permission.permissions);
            } else if permission.permissions != 0 {
                client.invalid_permissions = true;
            }
        }
    }
    unsafe {
        (client.library.thread_loop_signal)(client.loop_, false);
    }
}
static CLIENT_EVENTS: ClientEvents = ClientEvents {
    version: 0,
    info: Some(client_info),
    permissions: Some(client_permissions),
};

// Only a creation-time greeting is handled here. Media, graph messages and the
// issued endpoint remain on the original native socket, without a relay.
mod bootstrap {
    use super::*;
    use std::{io, os::fd::AsFd};

    pub const CLOCK: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("camera.native_socket_setup");
    const MAX_REPLY: usize = 256 * 1024;
    const HEADER: usize = 16;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Credentials {
        pub pid: u32,
        uid: u32,
        gid: u32,
    }
    fn failure(reason: R) -> CameraError {
        unavailable(S::SocketPeer, reason)
    }
    fn hello() -> [u8; 40] {
        // Audited PW 1.0.5/1.6.9: native v3 Core.hello, SPA Struct(Int(0)).
        // hello0 returns Core.info without creating Client1. libpipewire's
        // subsequent hello3 resets the core and creates its own Client1.
        let words = [0_u32, (1 << 24) | 24, 0, 0, 16, 14, 4, 4, 0, 0];
        let mut bytes = [0; 40];
        for (slot, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            slot.copy_from_slice(&word.to_ne_bytes());
        }
        bytes
    }
    fn generation_pong(generation: u64) -> [u8; 104] {
        // Core.pong(id0, seq0), then the audited client generation footer:
        // Struct { Id(0), Struct { Long(generation) } }. No reply is emitted.
        let words = [
            0_u32, 0x03000058, 1, 0, 32, 14, 4, 4, 0, 0, 4, 4, 0, 0, 40, 14, 4, 3, 0, 0, 16, 14, 8,
            5, 0, 0,
        ];
        let mut bytes = [0; 104];
        for (slot, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            slot.copy_from_slice(&word.to_ne_bytes());
        }
        bytes[96..].copy_from_slice(&generation.to_ne_bytes());
        bytes
    }
    fn pass_credentials(socket: &UnixStream, enabled: bool) -> Result<(), CameraError> {
        let value = c_int::from(enabled);
        if unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&value as *const c_int).cast(),
                std::mem::size_of_val(&value) as _,
            )
        } != 0
        {
            return Err(failure(R::SocketOption));
        }
        Ok(())
    }
    fn word(bytes: &[u8]) -> u32 {
        u32::from_ne_bytes(bytes[..4].try_into().expect("bounded protocol word"))
    }
    fn aligned(size: usize) -> Option<usize> {
        size.checked_add(std::mem::size_of::<usize>() - 1)
            .map(|size| size & !(std::mem::size_of::<usize>() - 1))
    }

    // Kernel recvmsg output is bounded by our aligned control buffer. Continue
    // over every valid cmsg even after refusal, to close all delivered rights.
    fn credentials(
        control: &[u8],
        flags: c_int,
        mut observe_right: impl FnMut(std::os::fd::BorrowedFd<'_>),
    ) -> Result<Credentials, R> {
        let header = unsafe { libc::CMSG_LEN(0) } as usize;
        let mut cursor = 0;
        let mut result = None;
        let mut invalid = flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0;
        while cursor < control.len() {
            if control.len() - cursor < header {
                invalid = true;
                break;
            }
            let item = unsafe {
                ptr::read_unaligned(control.as_ptr().add(cursor).cast::<libc::cmsghdr>())
            };
            let length = item.cmsg_len;
            if length < header || length > control.len() - cursor {
                invalid = true;
                break;
            }
            let payload = &control[cursor + header..cursor + length];
            if item.cmsg_level == libc::SOL_SOCKET && item.cmsg_type == libc::SCM_RIGHTS {
                invalid = true;
                for bytes in payload.as_chunks::<{ std::mem::size_of::<c_int>() }>().0 {
                    let fd = c_int::from_ne_bytes(*bytes);
                    if fd >= 0 {
                        // Every descriptor recvmsg delivered is newly owned.
                        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                        // Production passes a no-op; tests observe the actual
                        // kernel-delivered descriptor before its local close.
                        observe_right(fd.as_fd());
                        drop(fd);
                    }
                }
            } else if item.cmsg_level == libc::SOL_SOCKET && item.cmsg_type == libc::SCM_CREDENTIALS
            {
                if payload.len() != std::mem::size_of::<libc::ucred>() || result.is_some() {
                    invalid = true;
                } else {
                    let cred =
                        unsafe { ptr::read_unaligned(payload.as_ptr().cast::<libc::ucred>()) };
                    if cred.pid <= 0 {
                        invalid = true;
                    }
                    result = Some(Credentials {
                        pid: cred.pid as u32,
                        uid: cred.uid,
                        gid: cred.gid,
                    });
                }
            } else {
                invalid = true;
            }
            let Some(next) = aligned(length).and_then(|length| cursor.checked_add(length)) else {
                invalid = true;
                break;
            };
            // The final cmsg need not include its trailing alignment padding.
            cursor = next.min(control.len());
        }
        if invalid {
            Err(R::BootstrapAncillary)
        } else {
            result.ok_or(R::BootstrapCredentials)
        }
    }

    fn receive(
        socket: &UnixStream,
        bytes: &mut [u8],
        bound: &impl seeddesk_wait::Bound,
        mut observe_right: impl FnMut(std::os::fd::BorrowedFd<'_>),
    ) -> Result<(usize, Credentials), CameraError> {
        loop {
            if bound.remaining().is_some_and(|left| left.is_zero()) {
                return Err(failure(R::Timeout));
            }
            // More than the kernel's per-send maximum of 253 rights plus a
            // ucred. MSG_CTRUNC still refuses and closes every delivered right.
            let mut control: [libc::cmsghdr; 128] = unsafe { std::mem::zeroed() };
            let mut iov = libc::iovec {
                iov_base: bytes.as_mut_ptr().cast(),
                iov_len: bytes.len(),
            };
            let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
            message.msg_iov = &mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = std::mem::size_of_val(&control);
            let count = unsafe {
                libc::recvmsg(
                    socket.as_raw_fd(),
                    &mut message,
                    libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
                )
            };
            if count < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if error.kind() == io::ErrorKind::WouldBlock {
                    if !seeddesk_wait::ready(
                        socket.as_fd(),
                        seeddesk_wait::Interest::Readable,
                        bound,
                    )
                    .map_err(|_| failure(R::BootstrapIo))?
                    {
                        return Err(failure(R::Timeout));
                    }
                    continue;
                }
                return Err(failure(R::BootstrapIo));
            }
            let control = unsafe {
                std::slice::from_raw_parts(control.as_ptr().cast::<u8>(), message.msg_controllen)
            };
            let sender =
                credentials(control, message.msg_flags, &mut observe_right).map_err(failure)?;
            if count == 0 {
                return Err(failure(R::BootstrapIo));
            }
            return Ok((count as usize, sender));
        }
    }
    fn send(
        socket: &UnixStream,
        bytes: &[u8],
        bound: &impl seeddesk_wait::Bound,
    ) -> Result<(), CameraError> {
        let mut remaining = bytes;
        while !remaining.is_empty() {
            if bound.remaining().is_some_and(|left| left.is_zero()) {
                return Err(failure(R::Timeout));
            }
            let sent = unsafe {
                libc::send(
                    socket.as_raw_fd(),
                    remaining.as_ptr().cast(),
                    remaining.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if sent < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if error.kind() == io::ErrorKind::WouldBlock {
                    if !seeddesk_wait::ready(
                        socket.as_fd(),
                        seeddesk_wait::Interest::Writable,
                        bound,
                    )
                    .map_err(|_| failure(R::BootstrapIo))?
                    {
                        return Err(failure(R::Timeout));
                    }
                    continue;
                }
                return Err(failure(R::BootstrapIo));
            }
            if sent == 0 {
                return Err(failure(R::BootstrapIo));
            }
            remaining = &remaining[sent as usize..];
        }
        Ok(())
    }

    // Properties contribute only to frame shape, never identity, host
    // provenance, permissions or the journal. The footer is protocol state.
    struct Pods<'a>(&'a [u8]);
    impl<'a> Pods<'a> {
        fn take(&mut self, kind: u32) -> Option<&'a [u8]> {
            if self.0.len() < 8 || word(&self.0[4..]) != kind {
                return None;
            }
            let size = word(self.0) as usize;
            let end = 8_usize.checked_add(size)?;
            let next = end.checked_add(7)? & !7;
            let value = self.0.get(8..end)?;
            self.0 = self.0.get(next..)?;
            Some(value)
        }
        fn scalar(&mut self, kind: u32, size: usize) -> Option<&'a [u8]> {
            self.take(kind).filter(|value| value.len() == size)
        }
        fn string(&mut self) -> Option<()> {
            let value = self.take(8)?;
            (value.last() == Some(&0) && !value[..value.len() - 1].contains(&0)).then_some(())
        }
    }
    fn footer_generation(wire: &mut Pods<'_>) -> Option<Option<u64>> {
        if wire.0.is_empty() {
            return Some(None);
        }
        // Both audited versions emit only this single footer opcode. Refuse
        // unknown/duplicate entries, extra fields and trailing structures.
        let mut footer = Pods(wire.take(14)?);
        if word(footer.scalar(3, 4)?) != 0 {
            return None;
        }
        let mut value = Pods(footer.take(14)?);
        let generation = u64::from_ne_bytes(value.scalar(5, 8)?.try_into().ok()?);
        (value.0.is_empty() && footer.0.is_empty() && wire.0.is_empty()).then_some(Some(generation))
    }
    fn info_generation(body: &[u8]) -> Option<Option<u64>> {
        let mut wire = Pods(body);
        let mut info = Pods(wire.take(14)?);
        if word(info.scalar(4, 4)?) != 0 {
            return None;
        }
        info.scalar(4, 4)?; // cookie
        for _ in 0..4 {
            info.string()?;
        } // user, host, version, name
        info.scalar(5, 8)?; // change mask
        let mut properties = Pods(info.take(14)?);
        let count = word(properties.scalar(4, 4)?) as usize;
        if count > MAX_PROPERTIES {
            return None;
        }
        for _ in 0..count {
            properties.string()?;
            properties.string()?;
        }
        if !properties.0.is_empty() || !info.0.is_empty() {
            return None;
        }
        footer_generation(&mut wire)
    }
    fn reply<T>(
        uid: u32,
        mut receive: impl FnMut(&mut [u8]) -> Result<(usize, Credentials), CameraError>,
        authenticate: impl FnOnce(Credentials) -> Result<T, CameraError>,
    ) -> Result<(T, Option<u64>), CameraError> {
        let mut first = None;
        let mut proof = None;
        let mut authenticate = Some(authenticate);
        let mut take = |mut bytes: &mut [u8]| -> Result<(), CameraError> {
            while !bytes.is_empty() {
                let (count, sender) = receive(bytes)?;
                if count == 0 || count > bytes.len() {
                    return Err(failure(R::BootstrapFrame));
                }
                if sender.pid == 0
                    || sender.uid != uid
                    || first.is_some_and(|first| first != sender)
                {
                    return Err(failure(R::BootstrapCredentials));
                }
                if first.is_none() {
                    proof = Some(authenticate.take().expect("first sender only")(sender)?);
                    first = Some(sender);
                }
                bytes = &mut bytes[count..];
            }
            Ok(())
        };
        let mut header = [0; HEADER];
        take(&mut header)?;
        let size = word(&header[4..]) as usize;
        if word(&header) != 0
            || size >> 24 != 0
            || word(&header[12..]) != 0
            || !(8..=MAX_REPLY).contains(&size)
            || !size.is_multiple_of(8)
        {
            return Err(failure(R::BootstrapFrame));
        }
        let mut body = vec![0; size];
        take(&mut body)?;
        let generation = info_generation(&body).ok_or_else(|| failure(R::BootstrapFrame))?;
        Ok((
            proof.ok_or_else(|| failure(R::BootstrapCredentials))?,
            generation,
        ))
    }
    pub fn authenticate<T>(
        socket: &UnixStream,
        uid: u32,
        bound: &impl seeddesk_wait::Bound,
        verify: impl FnOnce(Credentials) -> Result<T, CameraError>,
    ) -> Result<T, CameraError> {
        pass_credentials(socket, true)?;
        send(socket, &hello(), bound)?;
        let (proof, generation) =
            reply(uid, |bytes| receive(socket, bytes, bound, |_| {}), verify)?;
        if let Some(generation) = generation {
            // Echo Core.info generation before donation: server recv_generation is monotonic and
            // survives hello3 even though libpipewire resets its local counter to 0.
            send(socket, &generation_pong(generation), bound)?;
        }
        // A failed bootstrap owns no donated FD: EndOnDrop ends the stream.
        // Successful sockets return to libpipewire's ordinary ancillary contract.
        pass_credentials(socket, false)?;
        Ok(proof)
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            collections::VecDeque,
            io::{Read, Write},
            os::fd::IntoRawFd,
        };

        fn pod(kind: u32, value: &[u8]) -> Vec<u8> {
            let mut out = Vec::from((value.len() as u32).to_ne_bytes());
            out.extend(kind.to_ne_bytes());
            out.extend(value);
            out.resize((out.len() + 7) & !7, 0);
            out
        }
        fn frame() -> Vec<u8> {
            let mut info = pod(4, &0_u32.to_ne_bytes());
            info.extend(pod(4, &123_u32.to_ne_bytes()));
            for text in [b"user\0".as_slice(), b"host\0", b"version\0", b"name\0"] {
                info.extend(pod(8, text));
            }
            info.extend(pod(5, &1_u64.to_ne_bytes()));
            info.extend(pod(14, &pod(4, &0_u32.to_ne_bytes())));
            let body = pod(14, &info);
            let mut frame = vec![0; HEADER];
            frame[4..8].copy_from_slice(&(body.len() as u32).to_ne_bytes());
            frame.extend(body);
            frame
        }
        fn with_footer(footer: &[u8]) -> Vec<u8> {
            let mut frame = frame();
            frame.extend(footer);
            let size = frame.len() - HEADER;
            frame[4..8].copy_from_slice(&(size as u32).to_ne_bytes());
            frame
        }
        fn generation_footer(generation: u64) -> Vec<u8> {
            let mut entry = pod(3, &0_u32.to_ne_bytes());
            entry.extend(pod(14, &pod(5, &generation.to_ne_bytes())));
            pod(14, &entry)
        }
        fn sender() -> Credentials {
            Credentials {
                pid: 123,
                uid: 1000,
                gid: 1000,
            }
        }
        fn fragmented(
            frame: Vec<u8>,
            fragment: usize,
            change_at: Option<usize>,
        ) -> Result<u32, CameraError> {
            let mut input: VecDeque<_> = frame.into();
            let mut calls = 0;
            reply(
                1000,
                |out| {
                    let count = out.len().min(fragment).min(input.len());
                    for byte in &mut out[..count] {
                        *byte = input.pop_front().unwrap();
                    }
                    let mut cred = sender();
                    if change_at == Some(calls) {
                        cred.pid += 1;
                    }
                    calls += 1;
                    Ok((count, cred))
                },
                |credentials| Ok(credentials.pid),
            )
            .map(|(proof, _)| proof)
        }
        #[test]
        fn greeting_and_fragmented_reply_preserve_the_next_native_message() {
            assert_eq!(
                hello()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .collect::<Vec<_>>(),
                [0, 0x01000018, 0, 0, 16, 14, 4, 4, 0, 0]
            );
            let original = frame();
            for fragment in 1..=original.len() {
                assert_eq!(fragmented(original.clone(), fragment, None), Ok(123));
            }
            let mut stream: VecDeque<_> = original.into();
            stream.extend([77, 88, 99]);
            let mut authenticated = 0;
            assert_eq!(
                reply(
                    1000,
                    |out| {
                        let count = out.len().min(3);
                        for byte in &mut out[..count] {
                            *byte = stream.pop_front().unwrap();
                        }
                        Ok((count, sender()))
                    },
                    |_| {
                        authenticated += 1;
                        Ok(())
                    }
                ),
                Ok(((), None))
            );
            assert_eq!(authenticated, 1);
            assert_eq!(stream.into_iter().collect::<Vec<_>>(), [77, 88, 99]);
            assert_eq!(
                fragmented(with_footer(&generation_footer(99)), 1, None),
                Ok(123)
            );
        }
        #[test]
        fn generation_footer_is_strict_and_absence_stays_explicit() {
            assert_eq!(info_generation(&frame()[HEADER..]), Some(None));
            for generation in [0, 1, u32::MAX as u64 + 1, u64::MAX] {
                let frame = with_footer(&generation_footer(generation));
                assert_eq!(info_generation(&frame[HEADER..]), Some(Some(generation)));
            }
            let valid = generation_footer(99);
            let mut unknown = valid.clone();
            unknown[16..20].copy_from_slice(&1_u32.to_ne_bytes());
            let mut wrong_type = valid.clone();
            wrong_type[12..16].copy_from_slice(&4_u32.to_ne_bytes());
            let mut wrong_scalar = valid.clone();
            wrong_scalar[36..40].copy_from_slice(&4_u32.to_ne_bytes());
            let duplicate_entry = pod(14, &[&valid[8..], &valid[8..]].concat());
            let extra_value = pod(
                14,
                &[
                    pod(3, &0_u32.to_ne_bytes()),
                    pod(
                        14,
                        &[pod(5, &99_u64.to_ne_bytes()), pod(4, &0_u32.to_ne_bytes())].concat(),
                    ),
                ]
                .concat(),
            );
            for footer in [
                unknown,
                wrong_type,
                wrong_scalar,
                duplicate_entry,
                extra_value,
                pod(14, &[]),
                [&valid[..], &valid[..]].concat(),
                pod(14, &pod(5, &99_u64.to_ne_bytes())),
            ] {
                assert!(fragmented(with_footer(&footer), 1, None).is_err());
            }
            for end in 1..valid.len() {
                assert!(info_generation(&with_footer(&valid[..end])[HEADER..]).is_none());
            }
        }
        #[test]
        fn bootstrap_preserves_ordered_server_generation_fence() {
            // Real send/recv, with no daemon or worker: the authenticated first
            // reply is already queued. Its successor must remain untouched.
            let (mut client, mut server) = UnixStream::pair().unwrap();
            client.set_nonblocking(true).unwrap();
            server.set_nonblocking(true).unwrap();
            pass_credentials(&client, true).unwrap();
            let generation = u32::MAX as u64 + 99;
            server
                .write_all(&with_footer(&generation_footer(generation)))
                .unwrap();
            server.write_all(&[77, 88, 99]).unwrap();
            let uid = unsafe { libc::getuid() };
            assert_eq!(
                authenticate(&client, uid, &seeddesk_wait::Forever, |cred| {
                    assert_eq!(cred.pid, std::process::id());
                    Ok(123)
                }),
                Ok(123)
            );
            // Stand in for lib's subsequent hello3, which has no footer while
            // its local counter is zero. The kernel stream retains send order.
            let mut hello3 = hello();
            hello3[32..36].copy_from_slice(&3_u32.to_ne_bytes());
            client.write_all(&hello3).unwrap();
            let mut sent = [0; 184];
            server.read_exact(&mut sent).unwrap();
            assert_eq!(&sent[..40], &hello());
            assert_eq!(&sent[144..], &hello3);
            let pong = &sent[40..144];
            assert_eq!(word(pong), 0);
            assert_eq!(word(&pong[4..]), 0x03000058);
            assert_eq!(word(&pong[8..]), 1);
            assert_eq!(word(&pong[12..]), 0);
            let mut wire = Pods(&pong[HEADER..]);
            let mut args = Pods(wire.take(14).unwrap());
            assert_eq!(word(args.scalar(4, 4).unwrap()), 0);
            assert_eq!(word(args.scalar(4, 4).unwrap()), 0);
            assert!(args.0.is_empty());
            let received = footer_generation(&mut wire).unwrap();
            assert_eq!(received, Some(generation));
            // Model the audited server semantics: absence leaves the fence;
            // subsequent client generations use max, including stale values.
            let mut server_generation = 0;
            for (next, expected) in [
                (received, generation),
                (None, generation),
                (Some(generation + 1), generation + 1),
                (Some(generation - 1), generation + 1),
            ] {
                if let Some(next) = next {
                    server_generation = server_generation.max(next);
                }
                assert_eq!(server_generation, expected);
            }
            let mut successor = [0; 3];
            client.read_exact(&mut successor).unwrap();
            assert_eq!(successor, [77, 88, 99]);
            assert_eq!(
                server.read(&mut [0; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );

            // An absent generation does not synthesize a zero-valued pong.
            let (client, mut server) = UnixStream::pair().unwrap();
            server.set_nonblocking(true).unwrap();
            pass_credentials(&client, true).unwrap();
            server.write_all(&frame()).unwrap();
            authenticate(&client, uid, &seeddesk_wait::Forever, |_| Ok(())).unwrap();
            let mut sent = [0; 40];
            server.read_exact(&mut sent).unwrap();
            assert_eq!(sent, hello());
            assert_eq!(
                server.read(&mut [0; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        #[test]
        fn wrong_credentials_truncation_and_non_info_frames_never_complete() {
            let valid = frame();
            for change_at in [0, 1, HEADER - 1, HEADER, valid.len() - 1] {
                // At the first fragment a different identity is deliberately
                // rejected by the injected service verifier, not a PID claim.
                let mut input: VecDeque<_> = valid.clone().into();
                let mut calls = 0;
                assert!(reply(
                    1000,
                    |out| {
                        out[0] = input.pop_front().unwrap();
                        let mut cred = sender();
                        if calls == change_at {
                            cred.pid += 1;
                        }
                        calls += 1;
                        Ok((1, cred))
                    },
                    |cred| if cred == sender() {
                        Ok(())
                    } else {
                        Err(CameraError::Unavailable)
                    }
                )
                .is_err());
            }
            assert!(reply(1001, |_| Ok((1, sender())), |_| Ok(())).is_err());
            for size in 0..valid.len() {
                assert!(fragmented(valid[..size].to_vec(), 3, None).is_err());
            }
            for (offset, value) in [
                (0, 1),
                (4, 0x01000008),
                (4, (MAX_REPLY + 8) as u32),
                (4, 7),
                (12, 1),
                (HEADER + 4, 0),
                (HEADER, u32::MAX),
            ] {
                let mut invalid = valid.clone();
                invalid[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
                assert!(fragmented(invalid, 2, None).is_err());
            }
            assert!(reply(1000, |out| Ok((out.len() + 1, sender())), |_| Ok(())).is_err());
        }
        fn control(kind: c_int, payload: &[u8]) -> Vec<u8> {
            let mut bytes = vec![0; unsafe { libc::CMSG_SPACE(payload.len() as u32) } as usize];
            let header = libc::cmsghdr {
                cmsg_len: unsafe { libc::CMSG_LEN(payload.len() as u32) } as _,
                cmsg_level: libc::SOL_SOCKET,
                cmsg_type: kind,
            };
            unsafe {
                ptr::write_unaligned(bytes.as_mut_ptr().cast::<libc::cmsghdr>(), header);
            }
            let start = unsafe { libc::CMSG_LEN(0) } as usize;
            bytes[start..start + payload.len()].copy_from_slice(payload);
            bytes
        }
        fn credential_control() -> Vec<u8> {
            let mut value = Vec::from(123_i32.to_ne_bytes());
            value.extend(1000_u32.to_ne_bytes());
            value.extend(1000_u32.to_ne_bytes());
            control(libc::SCM_CREDENTIALS, &value)
        }
        #[test]
        fn ancillary_refusals_close_every_delivered_right_even_after_truncation() {
            assert_eq!(
                credentials(&credential_control(), 0, |_| {}).unwrap(),
                sender()
            );
            assert!(credentials(&[], 0, |_| {}).is_err());
            let mut duplicate = credential_control();
            duplicate.extend(credential_control());
            assert!(credentials(&duplicate, 0, |_| {}).is_err());
            for flags in [0, libc::MSG_CTRUNC, libc::MSG_TRUNC] {
                let (a, _peer_a) = UnixStream::pair().unwrap();
                let (b, _peer_b) = UnixStream::pair().unwrap();
                let a = a.into_raw_fd();
                let b = b.into_raw_fd();
                let mut messages = credential_control();
                messages.extend(control(-1, &[0; 4])); // Refusal must not skip later rights.
                messages.extend(control(libc::SCM_RIGHTS, &a.to_ne_bytes()));
                messages.extend(control(libc::SCM_RIGHTS, &b.to_ne_bytes()));
                assert!(credentials(&messages, flags, |_| {}).is_err());
                for fd in [a, b] {
                    assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
                }
            }
            assert!(credentials(&[0; 1], 0, |_| {}).is_err());
            assert!(credentials(&control(libc::SCM_CREDENTIALS, &[0; 4]), 0, |_| {}).is_err());
            assert!(credentials(&control(-1, &[0; 4]), 0, |_| {}).is_err());
        }
        #[test]
        fn real_recvmsg_rejects_rights_and_closes_the_kernel_delivered_copy() {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            pass_credentials(&receiver, true).unwrap();
            let (right, _peer) = UnixStream::pair().unwrap();
            let mut ancillary = control(libc::SCM_RIGHTS, &right.as_raw_fd().to_ne_bytes());
            let byte = [1_u8];
            let mut iov = libc::iovec {
                iov_base: byte.as_ptr().cast_mut().cast(),
                iov_len: 1,
            };
            let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
            message.msg_iov = &mut iov;
            message.msg_iovlen = 1;
            message.msg_control = ancillary.as_mut_ptr().cast();
            message.msg_controllen = ancillary.len();
            assert_eq!(
                unsafe { libc::sendmsg(sender.as_raw_fd(), &message, libc::MSG_NOSIGNAL) },
                1
            );
            let mut delivered = None;
            assert!(
                receive(&receiver, &mut [0; 1], &seeddesk_wait::Forever, |fd| {
                    assert!(delivered.replace(fd.as_raw_fd()).is_none());
                    assert_ne!(fd.as_raw_fd(), right.as_raw_fd());
                    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
                    assert_ne!(flags, -1);
                    assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
                })
                .is_err()
            );
            // No intervening descriptor allocation: inspect the actual local
            // delivered copy, independently of any inherited fork copies.
            assert_eq!(
                unsafe { libc::fcntl(delivered.unwrap(), libc::F_GETFD) },
                -1
            );
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
            assert_ne!(unsafe { libc::fcntl(right.as_raw_fd(), libc::F_GETFD) }, -1);
            sender.write_all(&[7]).unwrap();
            let mut byte = [0; 1];
            let (count, observed) =
                receive(&receiver, &mut byte, &seeddesk_wait::Forever, |_| {}).unwrap();
            assert_eq!((count, byte), (1, [7]));
            assert_eq!(
                observed,
                Credentials {
                    pid: std::process::id(),
                    uid: unsafe { libc::getuid() },
                    gid: unsafe { libc::getgid() }
                }
            );
            pass_credentials(&receiver, false).unwrap();
            let mut enabled: c_int = 1;
            let mut length = std::mem::size_of_val(&enabled) as libc::socklen_t;
            assert_eq!(
                unsafe {
                    libc::getsockopt(
                        receiver.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_PASSCRED,
                        (&mut enabled as *mut c_int).cast(),
                        &mut length,
                    )
                },
                0
            );
            assert_eq!(enabled, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_ack_is_confined_to_pending_remote_and_never_clears_errors() {
        for (id, result, message) in [
            (0, 0, Some(LEGACY_POLICY_ACK)),
            (2, 0, Some(LEGACY_POLICY_ACK)),
            (1, -libc::EIO, Some(LEGACY_POLICY_ACK)),
            (1, 1, Some(LEGACY_POLICY_ACK)),
            (1, 0, None),
            (1, 0, Some(c"seeddesk-camera-default-deny-1 extra")),
            (1, 0, Some(c"unrelated error")),
        ] {
            let mut ack = RemoteAck::pending();
            let mut failed = false;
            assert!(!ack.notice(&mut failed, id, result, message));
            assert!(failed);
            assert!(!ack.pending);
            assert!(!ack.received);
            assert!(!ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
            assert!(failed);
            assert!(!ack.policy(failed, true, true));
        }
        // The monitor never enters the pending-remote phase.
        let mut monitor = RemoteAck::default();
        let mut failed = false;
        assert!(!monitor.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        assert!(failed);

        let mut ack = RemoteAck::pending();
        let mut failed = true;
        assert!(!ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        assert!(failed);
        assert!(!ack.received);

        let mut ack = RemoteAck::pending();
        let mut failed = false;
        assert!(ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        assert!(!failed);
        assert!(ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        ack.finish();
        // Retain the evidence for readback, but retire notification acceptance.
        assert!(ack.policy(failed, true, false));
        assert!(!ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        assert!(failed);
        assert!(!ack.policy(failed, true, true));
    }

    #[test]
    fn legacy_ack_still_requires_managed_identity_and_default_deny_readback() {
        let mut ack = RemoteAck::pending();
        let mut failed = false;
        assert_eq!(
            check_policy(ack.policy(failed, true, false), true, Some(0), false),
            Err(CameraError::IncompatiblePolicy)
        );
        // The audited 0.5 property path still needs no legacy notification.
        assert!(check_policy(ack.policy(failed, true, true), true, Some(0), false).is_ok());
        assert!(ack.notice(&mut failed, 1, 0, Some(LEGACY_POLICY_ACK)));
        let expected = (17, 91, 1234, 1000);
        assert!(client_identity_matches(
            17,
            Some(91),
            Some(1234),
            Some(1000),
            expected
        ));
        for identity in [
            (18, Some(91), Some(1234), Some(1000)),
            (17, None, Some(1234), Some(1000)),
            (17, Some(92), Some(1234), Some(1000)),
            (17, Some(91), None, Some(1000)),
            (17, Some(91), Some(1235), Some(1000)),
            (17, Some(91), Some(1234), None),
            (17, Some(91), Some(1234), Some(1001)),
        ] {
            let identity =
                client_identity_matches(identity.0, identity.1, identity.2, identity.3, expected);
            assert!(!identity);
            assert_eq!(
                check_policy(ack.policy(failed, true, false), identity, Some(0), false),
                Err(CameraError::IncompatiblePolicy)
            );
        }
        for property_ack in [false, true] {
            assert_eq!(
                check_policy(
                    ack.policy(failed, false, property_ack),
                    true,
                    Some(0),
                    false
                ),
                Err(CameraError::IncompatiblePolicy)
            );
        }
        ack.finish();
        let policy = ack.policy(failed, true, false);
        for (wildcard, other_grants) in [(None, false), (Some(PERM_RWX), false), (Some(0), true)] {
            assert_eq!(
                check_policy(policy, true, wildcard, other_grants),
                Err(CameraError::IncompatiblePolicy)
            );
        }
        assert!(check_policy(policy, true, Some(0), false).is_ok());
    }

    #[test]
    fn the_monitor_watches_only_nodes_that_can_be_cameras() {
        for class in [
            "Audio/Sink",
            "Audio/Source",
            "Stream/Output/Audio",
            "Stream/Input/Audio",
            "Stream/Input/Video",
            "Midi/Bridge",
        ] {
            assert!(!watches_node(Some(class)), "{class}");
        }
        for class in [Some("Video/Source"), Some("Video/Sink"), None] {
            assert!(watches_node(class), "{class:?}");
        }
        // A busy sound graph takes no room from the node limit.
        let watched = std::iter::repeat_n(Some("Stream/Output/Audio"), 300)
            .chain([Some("Video/Source")])
            .filter(|class| watches_node(*class))
            .count();
        assert_eq!(watched, 1);
        assert!(watched < MAX_NODES);
    }

    #[test]
    fn a_launch_may_own_at_most_its_limit_of_video_capture_streams() {
        let stream = Some("Stream/Input/Video");
        assert!(own_node_allowed(0, stream));
        assert!(own_node_allowed(MAX_OWN_NODES - 1, stream));
        assert!(!own_node_allowed(MAX_OWN_NODES, stream));
        assert_eq!(MAX_OWN_NODES, 64);
        for class in [Some("Video/Source"), Some("Audio/Source"), None] {
            assert!(!own_node_allowed(0, class), "{class:?}");
        }
    }

    #[test]
    fn the_camera_mark_not_the_name_makes_a_managed_client() {
        let mark = Some(MANAGED_ACCESS);
        for name in [
            Some("seeddesk-camera-0f1e"),
            Some("Some other name"),
            None,
            Some("WirePlumber"),
        ] {
            assert_eq!(client_kind(mark, name), ClientKind::Managed, "{name:?}");
        }
        assert_eq!(
            client_kind(None, Some("WirePlumber")),
            ClientKind::WirePlumber
        );
        assert_eq!(
            client_kind(Some("unrestricted"), Some("WirePlumber")),
            ClientKind::WirePlumber
        );
        for name in [Some("seeddesk-camera-0f1e"), Some("Firefox"), None] {
            assert_eq!(client_kind(None, name), ClientKind::Other, "{name:?}");
        }
    }

    #[test]
    fn a_node_is_judged_by_its_owner_before_anything_else() {
        let record = |managed| ClientRecord {
            serial: 1,
            name: None,
            managed,
        };
        let clients = BTreeMap::from([(30, record(true)), (31, record(true)), (32, record(false))]);
        // An own remote's client wins over its managed mark.
        assert_eq!(
            node_owner(Some(30), [30].into_iter(), &clients),
            NodeOwner::Own
        );
        assert_eq!(
            node_owner(Some(31), [30].into_iter(), &clients),
            NodeOwner::Managed
        );
        // No owner, an unmanaged owner (WirePlumber's cameras, a synthetic
        // camera of an unconfined program) or an unrecorded one.
        for owner in [None, Some(32), Some(33)] {
            assert_eq!(
                node_owner(owner, [30].into_iter(), &clients),
                NodeOwner::Other,
                "{owner:?}"
            );
        }
        assert_eq!(
            node_owner(Some(30), std::iter::empty(), &clients),
            NodeOwner::Managed
        );
    }
}
