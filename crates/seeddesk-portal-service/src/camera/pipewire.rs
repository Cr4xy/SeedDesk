//! Camera and microphone graph watcher process over the runtime-loaded
//! PipeWire 0.3 ABI.
//!
//! Follows the public PipeWire 1.0 core.h/node.h/proxy.h and SPA
//! hook.h/support/loop.h prefixes without build-host development headers.
//! Only registry binding, sync and info listeners are used: no media methods.
//! Reports both running Camera-role nodes and active readers of open
//! microphones from PipeWire's graph.
//!
//! One watcher process handles one PipeWire connection handed in on standard
//! input, prints JSON-line [`Report`]s to standard output, and exits on the
//! first graph failure or broken pipe. It has no clock, no commands and no
//! reconnect loop.

use super::{
    graph::{parses_works_when_idle, Graph, MicrophoneStarts, NodeProperties, SyncBarrier},
    CameraNodeIdentity, CameraOwner, CameraSnapshot,
};
use seeddesk_pipewire::ffi;
use seeddesk_wait::{first_readiness, Forever, Interest};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    collections::BTreeMap,
    ffi::{c_char, c_int, c_void, CStr},
    io::{self, Write},
    os::fd::{AsFd, BorrowedFd, IntoRawFd, OwnedFd},
    ptr,
    sync::OnceLock,
};

pub const ARGUMENT: &str = "--seeddesk-watch-cameras";

const READ_PERMISSION: u32 = 1 << 8;

/// One line emitted by the watcher process to the desktop over standard output.
/// Both ends are the same program file, so no wire version is carried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Report {
    Seen {
        snapshot: CameraSnapshot,
        started: bool,
        microphone_starts: MicrophoneStarts,
    },
    Ended {
        reason: String,
    },
}

/// Per-round output rule: holds output and start flags until core_info gives the server cookie,
/// then emits Seen on snapshot change or any camera/mic start, flushing owed Seen before Ended.
#[derive(Default)]
pub(super) struct OutputPlan {
    last: Option<CameraSnapshot>,
}

impl OutputPlan {
    pub(super) fn round(&mut self, graph: &mut Graph, failure: Option<String>) -> Vec<Report> {
        let mut reports = Vec::new();
        if graph.server_cookie().is_some() {
            let snapshot = graph.snapshot();
            let started = graph.take_started();
            let microphone_starts = graph.take_microphone_starts();
            if started || microphone_starts.any() || self.last.as_ref() != Some(&snapshot) {
                self.last = Some(snapshot.clone());
                reports.push(Report::Seen {
                    snapshot,
                    started,
                    microphone_starts,
                });
            }
        }
        if let Some(reason) = failure {
            reports.push(Report::Ended { reason });
        }
        reports
    }
}

/// -ENOENT on core (dead/hidden bind) and errors on non-registry objects are transient; other
/// core/registry errors end the watcher.
pub(super) fn ends_watcher(id: u32, result: c_int, registry: u32) -> bool {
    if id == ffi::PW_ID_CORE {
        result != -libc::ENOENT
    } else {
        id == registry
    }
}

fn write_report(out: &mut impl Write, report: &Report) -> io::Result<()> {
    let mut line = serde_json::to_vec(report).map_err(io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// Watcher child entry point: expects a nonzero connection ID arg, connected PipeWire socket on
/// stdin, and report pipe on stdout; always exits with 0.
pub fn run(arguments: &[String]) -> ! {
    let mut stdout = io::stdout().lock();
    let Some(connection_id) = arguments
        .first()
        .filter(|_| arguments.len() == 1)
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|id| *id != 0)
    else {
        let _ = write_report(
            &mut stdout,
            &Report::Ended {
                reason: "SeedDesk could not start its camera watcher. It keeps trying; Check again tries now.".to_owned(),
            },
        );
        std::process::exit(0);
    };
    let socket = match io::stdin().as_fd().try_clone_to_owned() {
        Ok(socket) => socket,
        Err(_) => {
            let _ = write_report(
                &mut stdout,
                &Report::Ended {
                    reason: "Camera observation could not retain its connection lifetime."
                        .to_owned(),
                },
            );
            std::process::exit(0);
        }
    };
    let result = library().and_then(|library| Connection::open(library, socket, connection_id));
    match result {
        Ok(connection) => {
            connection.serve(&mut stdout);
            std::process::exit(0);
        }
        Err(reason) => {
            let _ = write_report(&mut stdout, &Report::Ended { reason });
            std::process::exit(0);
        }
    }
}

unsafe fn properties(dict: *const ffi::SpaDict) -> NodeProperties {
    if dict.is_null() {
        return NodeProperties::default();
    }
    let get = |name: &CStr| -> Option<String> {
        // SAFETY: callback dictionaries and their strings stay live for this callback.
        unsafe { ffi::dict_value(dict, name, None) }
            .map(|value| value.to_string_lossy().into_owned())
    };
    NodeProperties {
        object_serial: get(c"object.serial").and_then(|v| v.parse().ok()),
        camera_role: get(c"media.role").map(|v| v == "Camera"),
        media_class: get(c"media.class"),
        works_when_idle: parses_works_when_idle(get(c"node.pause-on-idle").as_deref()),
        owner: CameraOwner {
            client_id: get(c"client.id").and_then(|v| v.parse().ok()),
            application_id: get(c"application.id"),
            application_name: get(c"application.name"),
            process_id: get(c"application.process.id").and_then(|v| v.parse().ok()),
        },
        device_id: get(c"device.id").and_then(|v| v.parse().ok()),
        name: get(c"node.name"),
        description: get(c"node.description"),
    }
}

fn library() -> Result<&'static ffi::Library, String> {
    static LIBRARY: OnceLock<Result<ffi::Library, String>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            let library = ffi::Library::load_detailed().map_err(|error| match error {
                ffi::LoadError::Unavailable => {
                    "Camera observation requires libpipewire-0.3.".to_owned()
                }
                ffi::LoadError::MissingSymbol(_) => {
                    "The installed PipeWire library cannot observe the camera graph.".to_owned()
                }
            })?;
            // SAFETY: initialization accepts null arguments and happens once.
            unsafe {
                (library.init)(ptr::null_mut(), ptr::null_mut());
            }
            Ok(library)
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct Binding {
    events: *const Events,
    identity: CameraNodeIdentity,
    local_id: u32,
    proxy: Cell<*mut c_void>,
    node_hook: UnsafeCell<ffi::SpaHook>,
    proxy_hook: UnsafeCell<ffi::SpaHook>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        let proxy = self.proxy.replace(ptr::null_mut());
        if !proxy.is_null() {
            // SAFETY: only the watcher thread uses these live proxies. Unlink
            // before destroying so a callback cannot reenter a dropped Binding.
            unsafe {
                ffi::hook_remove(self.node_hook.get());
                ffi::hook_remove(self.proxy_hook.get());
                ((*self.events).library.proxy_destroy)(proxy);
            }
        }
    }
}

struct Events {
    library: &'static ffi::Library,
    core: *mut c_void,
    registry: Cell<*mut c_void>,
    registry_id: Cell<u32>,
    graph: RefCell<Graph>,
    bindings: RefCell<BTreeMap<u32, Box<Binding>>>,
    barrier: RefCell<SyncBarrier>,
    dirty: Cell<bool>,
    failure: RefCell<Option<String>>,
}

impl Events {
    fn fail(&self, reason: &str) {
        *self.failure.borrow_mut() = Some(reason.to_owned());
    }

    fn sync(&self) {
        if !self.barrier.borrow_mut().begin() {
            return;
        }
        // SAFETY: core is a live PipeWire interface and this ABI prefix is the
        // core method table; no callbacks run synchronously for core.sync.
        unsafe {
            let interface = &*self.core.cast::<ffi::SpaInterface>();
            let methods = &*interface.cb.funcs.cast::<ffi::CoreMethods>();
            let Some(sync) = methods.sync else {
                self.fail("The host camera graph cannot be synchronized.");
                return;
            };
            let seq = sync(interface.cb.data, ffi::PW_ID_CORE, 0);
            if seq < 0 {
                self.fail("The host camera graph could not be synchronized.");
            } else {
                self.barrier.borrow_mut().issued(seq);
            }
        }
    }
}

static CORE_EVENTS: ffi::CoreEvents = ffi::CoreEvents {
    version: ffi::PW_VERSION_CORE_EVENTS,
    info: Some(core_info),
    done: Some(core_done),
    ping: None,
    error: Some(core_error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
};
static REGISTRY_EVENTS: ffi::RegistryEvents = ffi::RegistryEvents {
    version: ffi::PW_VERSION_REGISTRY_EVENTS,
    global: Some(global),
    global_remove: Some(global_remove),
};
static NODE_EVENTS: ffi::NodeEvents = ffi::NodeEvents {
    version: ffi::PW_VERSION_NODE_EVENTS,
    info: Some(node_info),
    param: None,
};
static PROXY_EVENTS: ffi::ProxyEvents = ffi::ProxyEvents {
    version: ffi::PW_VERSION_PROXY_EVENTS,
    destroy: Some(proxy_destroy),
    bound: None,
    removed: Some(proxy_removed),
    done: None,
    error: Some(proxy_error),
};

unsafe extern "C" fn core_info(data: *mut c_void, info: *const ffi::PwCoreInfo) {
    // SAFETY: listener data and info are live throughout this callback.
    let (events, info) = unsafe { (&*data.cast::<Events>(), &*info) };
    if events
        .graph
        .borrow()
        .server_cookie()
        .is_some_and(|cookie| cookie != info.cookie)
    {
        events.fail("The media server was replaced. SeedDesk is reconnecting.");
    }
    events.graph.borrow_mut().server(info.cookie);
    events.dirty.set(true);
}

unsafe extern "C" fn core_done(data: *mut c_void, id: u32, seq: c_int) {
    // SAFETY: listener data remains boxed until the process ends.
    let events = unsafe { &*data.cast::<Events>() };
    if let Some(covered) = events.barrier.borrow_mut().complete(id, seq) {
        if covered {
            events.graph.borrow_mut().set_synced(true);
        }
        events.dirty.set(true);
    }
}

unsafe extern "C" fn core_error(
    data: *mut c_void,
    id: u32,
    _seq: c_int,
    result: c_int,
    _message: *const c_char,
) {
    // SAFETY: listener data remains live for this callback.
    let events = unsafe { &*data.cast::<Events>() };
    let identity = events
        .bindings
        .borrow()
        .values()
        .find(|binding| binding.local_id == id)
        .map(|binding| binding.identity);
    if let Some(identity) = identity {
        events.graph.borrow_mut().unreadable(identity);
        events.dirty.set(true);
    } else if ends_watcher(id, result, events.registry_id.get()) {
        events.fail(
            "The media server is not answering. SeedDesk keeps trying; Check again tries now.",
        );
    }
}

unsafe extern "C" fn global(
    data: *mut c_void,
    id: u32,
    permissions: u32,
    kind: *const c_char,
    version: u32,
    dict: *const ffi::SpaDict,
) {
    // SAFETY: data and callback strings have PipeWire's declared lifetimes.
    let events = unsafe { &*data.cast::<Events>() };
    if kind.is_null() {
        return;
    }
    let kind = unsafe { CStr::from_ptr(kind) };
    if kind == ffi::PW_TYPE_INTERFACE_LINK_C {
        if !dict.is_null() {
            // SAFETY: callback dictionaries stay live for this callback.
            let output = unsafe { ffi::dict_value(dict, c"link.output.node", None) }
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u32>().ok());
            let input = unsafe { ffi::dict_value(dict, c"link.input.node", None) }
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u32>().ok());
            if let (Some(output_node), Some(input_node)) = (output, input) {
                events.graph.borrow_mut().link(id, output_node, input_node);
                events.dirty.set(true);
            }
        }
        return;
    }
    if kind != ffi::PW_TYPE_INTERFACE_NODE_C {
        return;
    }
    // SAFETY: the dictionary is live for this callback.
    let props = unsafe { properties(dict) };
    // Bind every visible node because camera role, state, and pause-on-idle may arrive only in
    // NodeInfo.
    let old = events.bindings.borrow_mut().remove(&id);
    drop(old);
    let identity = events.graph.borrow_mut().add(id, props);
    events.barrier.borrow_mut().request();
    events.dirty.set(true);
    if permissions & READ_PERMISSION == 0 {
        return;
    }
    // SAFETY: the live registry interface has this public method-table prefix.
    let proxy = unsafe {
        ffi::registry_bind(
            events.registry.get(),
            id,
            ffi::PW_TYPE_INTERFACE_NODE_C.as_ptr(),
            version.min(ffi::PW_VERSION_NODE),
        )
    };
    if proxy.is_null() {
        return;
    }
    let binding = Box::new(Binding {
        events,
        identity,
        // SAFETY: a newly created live proxy.
        local_id: unsafe { (events.library.proxy_get_id)(proxy) },
        proxy: Cell::new(proxy),
        node_hook: UnsafeCell::new(ffi::SpaHook::empty()),
        proxy_hook: UnsafeCell::new(ffi::SpaHook::empty()),
    });
    let data = (&*binding as *const Binding).cast_mut().cast();
    // SAFETY: the box remains at the same address in the map until the proxy
    // is destroyed; callbacks use interior mutability and no borrow crosses
    // either of these calls.
    unsafe {
        (events.library.proxy_add_listener)(proxy, binding.proxy_hook.get(), &PROXY_EVENTS, data);
        (events.library.proxy_add_object_listener)(
            proxy,
            binding.node_hook.get(),
            (&NODE_EVENTS as *const ffi::NodeEvents).cast(),
            data,
        );
    }
    events.bindings.borrow_mut().insert(id, binding);
}

unsafe extern "C" fn global_remove(data: *mut c_void, id: u32) {
    // SAFETY: listener data outlives the live registry.
    let events = unsafe { &*data.cast::<Events>() };
    let binding = events.bindings.borrow_mut().remove(&id);
    if let Some(binding) = binding {
        events.graph.borrow_mut().remove(binding.identity);
        events.dirty.set(true);
        drop(binding);
    } else if events.graph.borrow_mut().remove_global(id) {
        // A link or an unbound node still has a reducer entry.
        events.dirty.set(true);
    }
}

unsafe extern "C" fn node_info(data: *mut c_void, info: *const ffi::PwNodeInfo) {
    // SAFETY: binding and info remain valid throughout this callback.
    let (binding, info) = unsafe { (&*data.cast::<Binding>(), &*info) };
    // SAFETY: Events owns this binding and outlives it.
    let events = unsafe { &*binding.events };
    // SAFETY: callback dictionaries are valid until the callback returns.
    let props = if info.change_mask & ffi::PW_NODE_CHANGE_MASK_PROPS != 0 {
        Some(unsafe { properties(info.props) })
    } else {
        None
    };
    let state = (info.change_mask & ffi::PW_NODE_CHANGE_MASK_STATE != 0).then_some(info.state);
    events
        .graph
        .borrow_mut()
        .info(binding.identity, state, props);
    events.dirty.set(true);
}

unsafe extern "C" fn proxy_destroy(data: *mut c_void) {
    // SAFETY: the binding stays allocated until destruction returns.
    let binding = unsafe { &*data.cast::<Binding>() };
    binding.proxy.set(ptr::null_mut());
    // SAFETY: remove our two hooks while their lists are still live.
    unsafe {
        ffi::hook_remove(binding.node_hook.get());
        ffi::hook_remove(binding.proxy_hook.get());
    }
    // SAFETY: Events outlives the binding.
    let events = unsafe { &*binding.events };
    // Losing a proxy is not proof that its registry global stopped running.
    // Retire the known state until an explicit registry removal arrives.
    events.graph.borrow_mut().unreadable(binding.identity);
    events.dirty.set(true);
}

unsafe extern "C" fn proxy_removed(data: *mut c_void) {
    // SAFETY: a removal callback is delivered to a still-live proxy.
    let binding = unsafe { &*data.cast::<Binding>() };
    let proxy = binding.proxy.get();
    if !proxy.is_null() {
        // SAFETY: only the loop thread owns and destroys proxies.
        unsafe {
            ((*binding.events).library.proxy_destroy)(proxy);
        }
    }
}

unsafe extern "C" fn proxy_error(
    data: *mut c_void,
    _seq: c_int,
    _result: c_int,
    _message: *const c_char,
) {
    // SAFETY: listener data and its owning Events are live for this callback.
    let binding = unsafe { &*data.cast::<Binding>() };
    let events = unsafe { &*binding.events };
    events.graph.borrow_mut().unreadable(binding.identity);
    events.dirty.set(true);
}

fn connect_owned(
    library: &ffi::Library,
    context: *mut c_void,
    socket: OwnedFd,
) -> Result<*mut c_void, String> {
    // SAFETY: context is live and the fixed protocol name is NUL terminated.
    let ready =
        !unsafe { (library.context_find_protocol)(context, ffi::PW_PROTOCOL_NATIVE_C.as_ptr()) }
            .is_null();
    if !ready {
        return Err("The host PipeWire native protocol is unavailable.".to_owned());
    }
    // SAFETY: PipeWire takes ownership of this duplicated descriptor; on NULL
    // this process exits immediately, so any descriptor cleanup belongs to the OS.
    let core =
        unsafe { (library.context_connect_fd)(context, socket.into_raw_fd(), ptr::null_mut(), 0) };
    ptr::NonNull::new(core)
        .map(ptr::NonNull::as_ptr)
        .ok_or_else(|| "The host PipeWire camera graph could not be connected.".to_owned())
}

struct Connection {
    loop_: *mut ffi::PwLoop,
    core_hook: UnsafeCell<ffi::SpaHook>,
    registry_hook: UnsafeCell<ffi::SpaHook>,
    events: Box<Events>,
}

impl Connection {
    fn open(
        library: &'static ffi::Library,
        socket: OwnedFd,
        connection_id: u64,
    ) -> Result<Box<Self>, String> {
        // SAFETY: create the documented loop/context with default properties.
        let loop_ = unsafe { (library.loop_new)(ptr::null()) };
        if loop_.is_null() {
            return Err("Camera observation could not create its event loop.".to_owned());
        }
        // SAFETY: loop is live; context takes ownership of optional properties.
        let context = unsafe { (library.context_new)(loop_.cast(), ptr::null_mut(), 0) };
        if context.is_null() {
            return Err("Camera observation could not create its PipeWire context.".to_owned());
        }
        let core = connect_owned(library, context, socket)?;
        let mut barrier = SyncBarrier::default();
        barrier.request();
        let events = Box::new(Events {
            library,
            core,
            registry: Cell::new(ptr::null_mut()),
            registry_id: Cell::new(0),
            graph: RefCell::new(Graph::new(connection_id)),
            bindings: RefCell::new(BTreeMap::new()),
            barrier: RefCell::new(barrier),
            dirty: Cell::new(true),
            failure: RefCell::new(None),
        });
        let connection = Box::new(Self {
            loop_,
            core_hook: UnsafeCell::new(ffi::SpaHook::empty()),
            registry_hook: UnsafeCell::new(ffi::SpaHook::empty()),
            events,
        });
        let data = (&*connection.events as *const Events).cast_mut().cast();
        // SAFETY: the core interface and its methods follow the documented
        // prefix; boxed hooks/events keep their addresses until exit.
        unsafe {
            let interface = &*core.cast::<ffi::SpaInterface>();
            let methods = &*interface.cb.funcs.cast::<ffi::CoreMethods>();
            let add = methods
                .add_listener
                .ok_or("The host camera graph has no core listener.")?;
            if add(
                interface.cb.data,
                connection.core_hook.get(),
                &CORE_EVENTS,
                data,
            ) < 0
            {
                return Err("The host camera graph could not be observed.".to_owned());
            }
            let get = methods
                .get_registry
                .ok_or("The host camera graph has no registry.")?;
            let registry = get(interface.cb.data, ffi::PW_VERSION_REGISTRY, 0);
            if registry.is_null() {
                return Err("The host camera graph registry is unavailable.".to_owned());
            }
            connection.events.registry.set(registry);
            connection
                .events
                .registry_id
                .set((library.proxy_get_id)(registry));
            (library.proxy_add_object_listener)(
                registry,
                connection.registry_hook.get(),
                (&REGISTRY_EVENTS as *const ffi::RegistryEvents).cast(),
                data,
            );
        }
        Ok(connection)
    }

    fn serve(&self, stdout: &mut impl Write) {
        // SAFETY: the loop owns its SPA loop-control interface for its lifetime.
        let interface = unsafe { &*(*self.loop_).control };
        // SAFETY: public loop-control table prefix and live function pointers.
        let methods = unsafe { &*interface.cb.funcs.cast::<ffi::LoopMethods>() };
        let object = interface.cb.data;
        let Some(get_fd) = methods.get_fd else {
            let _ = write_report(
                stdout,
                &Report::Ended {
                    reason: "The camera graph has no event descriptor.".to_owned(),
                },
            );
            return;
        };
        let Some(enter) = methods.enter else {
            let _ = write_report(
                stdout,
                &Report::Ended {
                    reason: "The camera graph cannot enter its event loop.".to_owned(),
                },
            );
            return;
        };
        let Some(iterate) = methods.iterate else {
            let _ = write_report(
                stdout,
                &Report::Ended {
                    reason: "The camera graph cannot dispatch events.".to_owned(),
                },
            );
            return;
        };
        // SAFETY: this is the single thread entering and dispatching this loop.
        let fd = unsafe {
            enter(object);
            get_fd(object)
        };
        if fd < 0 {
            let _ = write_report(
                stdout,
                &Report::Ended {
                    reason: "The camera graph event descriptor is unavailable.".to_owned(),
                },
            );
            return;
        }
        let mut output = OutputPlan::default();
        // SAFETY: PipeWire keeps its loop descriptor open until this process exits.
        let watched = unsafe { BorrowedFd::borrow_raw(fd) };
        loop {
            let mut failure = self.events.failure.borrow_mut().take();
            if failure.is_none() {
                self.events.sync();
                failure = self.events.failure.borrow_mut().take();
            }
            if self.events.dirty.replace(false) || failure.is_some() {
                for report in output.round(&mut self.events.graph.borrow_mut(), failure.clone()) {
                    if write_report(stdout, &report).is_err() {
                        return;
                    }
                }
            }
            if failure.is_some() {
                return;
            }
            if first_readiness(&[(watched, Interest::Readable)], &Forever).is_err() {
                for report in output.round(
                    &mut self.events.graph.borrow_mut(),
                    Some("The camera graph event channel failed.".to_owned()),
                ) {
                    let _ = write_report(stdout, &report);
                }
                return;
            }
            // SAFETY: zero-time iteration drains only immediately ready events.
            if unsafe { iterate(object, 0) } < 0 {
                let reason = self.events.failure.borrow_mut().take().unwrap_or_else(|| {
                    "The media server closed the connection. SeedDesk is reconnecting.".to_owned()
                });
                for report in output.round(&mut self.events.graph.borrow_mut(), Some(reason)) {
                    let _ = write_report(stdout, &report);
                }
                return;
            }
        }
    }
}
