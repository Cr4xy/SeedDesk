//! Showing one camera from the PipeWire remote a Camera portal returned.
//!
//! The portal's remote exposes only the cameras its caller was allowed, so
//! every Video/Source node the registry announces on it is one of them. The
//! consumer prefers nodes that also say they are cameras, takes the one first
//! announced, and asks for it by its object serial through `target.object`,
//! as other portal consumers do (`pipewiresrc target-object=`). When that node
//! goes away it moves to another, and says there is no camera once none is
//! left.
//!
//! Frames are converted on PipeWire's loop thread into opaque BGRA
//! ([`crate::video`]) and kept in one latest-frame slot: a window that draws
//! slower than the camera delivers sees the newest picture and never a queue.
//! Every new frame and every change of [`Status`] calls the waker the caller
//! gave, which is expected to wake its event loop; nothing here blocks the
//! caller's thread.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr;
use std::sync::Mutex;

use crate::ffi::{self, Library, SpaHook, SpaPod, StreamEvents};
use crate::pod::Pod;
use crate::video::{self, Plane, VideoFormat};

/// How many properties of one global are read: far more than a node has.
const MAX_PROPERTIES: usize = 256;
/// How many camera nodes are remembered: more than any machine has.
const MAX_NODES: usize = 32;
const STREAM_BUFFERS: [u32; 3] = [4, 2, 8];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Connected, and waiting for the camera's first picture.
    Starting,
    Showing,
    /// The remote offers no camera, or the last one went away.
    NoCamera,
    Stopped(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// libpipewire is not installed, or lacks a call this consumer makes.
    Library(String),
    Connection(String),
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Library(reason) | Self::Connection(reason) => f.write_str(reason),
        }
    }
}

/// One picture: opaque BGRA rows of `width * 4` bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: u32,
    pub serial: u64,
    /// Whether the node says it is a camera (`media.role=Camera`).
    pub camera: bool,
}

pub fn camera_node(id: u32, kind: &str, properties: &[(String, String)]) -> Option<Node> {
    let property = |key: &str| {
        properties
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    if kind != ffi::PW_TYPE_INTERFACE_NODE || property("media.class") != Some("Video/Source") {
        return None;
    }
    Some(Node {
        id,
        serial: property("object.serial")?.parse().ok()?,
        camera: property("media.role") == Some("Camera"),
    })
}

/// The node to show: a declared camera before any other video source, the
/// one announced first among equals.
pub fn choose(nodes: &[Node]) -> Option<&Node> {
    nodes
        .iter()
        .find(|node| node.camera)
        .or_else(|| nodes.first())
}

pub fn stream_properties(node: &Node) -> String {
    format!(
        "media.type=Video media.category=Capture media.role=Camera \
         node.name=seeddesk-camera node.description=\"SeedDesk Camera\" \
         target.object={}",
        node.serial
    )
}

pub fn chunk_bytes(mapped: &[u8], offset: u32, size: u32) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(size).ok()?)?;
    (size > 0).then_some(())?;
    mapped.get(start..end)
}

pub fn buffers() -> Pod {
    Pod::object(
        ffi::SPA_TYPE_OBJECT_PARAM_BUFFERS,
        ffi::SPA_PARAM_BUFFERS,
        &[
            (
                ffi::SPA_PARAM_BUFFERS_BUFFERS,
                Pod::choice(ffi::SPA_CHOICE_RANGE, ffi::SPA_TYPE_INT, &STREAM_BUFFERS),
            ),
            (
                ffi::SPA_PARAM_BUFFERS_DATA_TYPE,
                Pod::choice(
                    ffi::SPA_CHOICE_FLAGS,
                    ffi::SPA_TYPE_INT,
                    &[(1 << ffi::SPA_DATA_MEM_PTR) | (1 << ffi::SPA_DATA_MEM_FD)],
                ),
            ),
        ],
    )
}

/// What the application thread reads.
struct Published {
    status: Status,
    latest: Option<Frame>,
    /// A taken frame's memory, given back for the next conversion.
    spare: Vec<u8>,
}

/// Touched only on PipeWire's loop thread or under its lock.
struct Graph {
    nodes: Vec<Node>,
    shown: Option<Node>,
    stream: *mut c_void,
    stream_hook: Option<Box<SpaHook>>,
    format: Option<VideoFormat>,
    /// The sync that says the registry's first announcements are all in.
    first_sync: Option<c_int>,
    enumerated: bool,
}

struct Shared {
    library: Library,
    core: *mut c_void,
    published: Mutex<Published>,
    graph: Mutex<Graph>,
    wake: Box<dyn Fn() + Send + Sync>,
}

// SAFETY: the raw PipeWire handles are only used on PipeWire's loop thread
// with its lock held, or after that thread has stopped; everything else is
// behind mutexes.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    fn publish(&self, change: impl FnOnce(&mut Published) -> bool) {
        let changed = change(
            &mut self
                .published
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if changed {
            (self.wake)();
        }
    }

    fn set_status(&self, status: Status) {
        self.publish(|published| {
            if published.status == status {
                return false;
            }
            published.status = status;
            true
        });
    }

    fn graph(&self) -> std::sync::MutexGuard<'_, Graph> {
        self.graph
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

static STREAM_EVENTS: StreamEvents = StreamEvents {
    state_changed: Some(on_state_changed),
    param_changed: Some(on_param_changed),
    process: Some(on_process),
    ..StreamEvents::none()
};

static REGISTRY_EVENTS: ffi::RegistryEvents = ffi::RegistryEvents {
    version: ffi::PW_VERSION_REGISTRY_EVENTS,
    global: Some(on_global),
    global_remove: Some(on_global_remove),
};

static CORE_EVENTS: ffi::CoreEvents = ffi::CoreEvents {
    version: ffi::PW_VERSION_CORE_EVENTS,
    info: None,
    done: Some(on_core_done),
    ping: None,
    error: Some(on_core_error),
    remove_id: None,
    bound_id: None,
    add_mem: None,
    remove_mem: None,
};

pub struct Camera {
    shared: *mut Shared,
    thread_loop: *mut c_void,
    context: *mut c_void,
    registry: *mut c_void,
    core_hook: Box<SpaHook>,
    registry_hook: Box<SpaHook>,
}

// SAFETY: the handles are only touched with PipeWire's loop stopped or
// locked; see `Shared`.
unsafe impl Send for Camera {}

impl Camera {
    /// Connects to an `OpenPipeWireRemote` fd and streams its first camera; `wake` runs on
    /// PipeWire's thread whenever `Camera::take` has updates.
    /// Errors: `Unavailable::Library` if libpipewire is unusable, `Unavailable::Connection` if the
    /// remote fails.
    pub fn open(
        remote: OwnedFd,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, Unavailable> {
        let library = Library::load().map_err(Unavailable::Library)?;
        // SAFETY: pw_init accepts null arguments.
        unsafe { (library.init)(ptr::null_mut(), ptr::null_mut()) };
        // SAFETY: a constant name and no properties.
        let thread_loop =
            unsafe { (library.thread_loop_new)(c"seeddesk-camera".as_ptr(), ptr::null()) };
        if thread_loop.is_null() {
            return Err(Unavailable::Connection(
                "the PipeWire loop could not be created".to_owned(),
            ));
        }
        let fail = |library: &Library, context: *mut c_void, reason: &str| {
            // SAFETY: nothing has started; these are the handles made so far.
            unsafe {
                if !context.is_null() {
                    (library.context_destroy)(context);
                }
                (library.thread_loop_destroy)(thread_loop);
            }
            Unavailable::Connection(reason.to_owned())
        };
        // SAFETY: the loop is live and not yet running.
        let context = unsafe {
            (library.context_new)(
                (library.thread_loop_get_loop)(thread_loop),
                ptr::null_mut(),
                0,
            )
        };
        if context.is_null() {
            return Err(fail(
                &library,
                context,
                "the PipeWire context could not be created",
            ));
        }
        // SAFETY: PipeWire takes the descriptor over, closing it with the core.
        let core = unsafe {
            (library.context_connect_fd)(context, remote.into_raw_fd(), ptr::null_mut(), 0)
        };
        if core.is_null() {
            return Err(fail(&library, context, "the camera connection was refused"));
        }
        let shared = Box::into_raw(Box::new(Shared {
            library,
            core,
            published: Mutex::new(Published {
                status: Status::Starting,
                latest: None,
                spare: Vec::new(),
            }),
            graph: Mutex::new(Graph {
                nodes: Vec::new(),
                shown: None,
                stream: ptr::null_mut(),
                stream_hook: None,
                format: None,
                first_sync: None,
                enumerated: false,
            }),
            wake: Box::new(wake),
        }));
        let mut core_hook = SpaHook::new();
        let mut registry_hook = SpaHook::new();
        // SAFETY: the loop is not running, so this thread is its only user;
        // the hooks and `shared` live until `Drop` has removed them.
        let registry = unsafe {
            ffi::core_add_listener(core, &mut *core_hook, &CORE_EVENTS, shared.cast());
            let registry = ffi::core_get_registry(core);
            if !registry.is_null() {
                ffi::registry_add_listener(
                    registry,
                    &mut *registry_hook,
                    &REGISTRY_EVENTS,
                    shared.cast(),
                );
                let sync = core_sync(core);
                (*shared).graph().first_sync = Some(sync);
            }
            registry
        };
        let camera = Self {
            shared,
            thread_loop,
            context,
            registry,
            core_hook,
            registry_hook,
        };
        if registry.is_null() {
            return Err(Unavailable::Connection(
                "the camera connection lists nothing".to_owned(),
            ));
        }
        // SAFETY: everything the loop calls into is in place.
        if unsafe { ((*shared).library.thread_loop_start)(thread_loop) } < 0 {
            return Err(Unavailable::Connection(
                "the PipeWire loop could not start".to_owned(),
            ));
        }
        Ok(camera)
    }

    pub fn take(&self) -> (Status, Option<Frame>) {
        let mut published = self
            .shared()
            .published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (published.status.clone(), published.latest.take())
    }

    /// Gives a taken frame's memory back, so the next picture is converted
    /// into it rather than into a new allocation.
    pub fn recycle(&self, frame: Frame) {
        let mut published = self
            .shared()
            .published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if published.spare.capacity() < frame.pixels.capacity() {
            published.spare = frame.pixels;
        }
    }

    fn shared(&self) -> &Shared {
        // SAFETY: `shared` lives until `Drop`.
        unsafe { &*self.shared }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: stopping the loop first means no callback runs while the
        // stream, the proxies and `shared` are released below.
        unsafe {
            let library = &(*self.shared).library;
            (library.thread_loop_stop)(self.thread_loop);
            destroy_stream(&*self.shared);
            ffi::hook_remove(&mut *self.registry_hook);
            if !self.registry.is_null() {
                (library.proxy_destroy)(self.registry);
            }
            ffi::hook_remove(&mut *self.core_hook);
            (library.core_disconnect)((*self.shared).core);
            (library.context_destroy)(self.context);
            (library.thread_loop_destroy)(self.thread_loop);
            drop(Box::from_raw(self.shared));
        }
    }
}

/// `pw_core_sync`, an inline function of `pipewire/core.h`, answered by a
/// `done` event carrying the sequence number it returns.
///
/// # Safety
/// `core` must be live, with the loop locked or not yet running.
unsafe fn core_sync(core: *mut c_void) -> c_int {
    // SAFETY: as `ffi::core_get_registry`.
    unsafe {
        let interface = &*core.cast::<ffi::SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<CoreSyncMethods>();
        match methods.sync {
            Some(sync) => sync(interface.cb.data, ffi::PW_ID_CORE, 0),
            None => -1,
        }
    }
}

/// `struct pw_core_methods` as far as `sync`, with its real signature.
#[repr(C)]
struct CoreSyncMethods {
    version: u32,
    add_listener: ffi::Callback,
    hello: ffi::Callback,
    sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
}

/// Stops showing the current node, if any.
///
/// # Safety
/// On PipeWire's loop thread with its lock held, or with the loop stopped.
unsafe fn destroy_stream(shared: &Shared) {
    let (stream, hook) = {
        let mut graph = shared.graph();
        graph.format = None;
        graph.shown = None;
        (
            std::mem::replace(&mut graph.stream, ptr::null_mut()),
            graph.stream_hook.take(),
        )
    };
    if !stream.is_null() {
        // SAFETY: the caller holds the loop; destroying the stream ends its
        // callbacks before its hook is freed below.
        unsafe { (shared.library.stream_destroy)(stream) };
    }
    drop(hook);
}

/// Shows the best remaining node, or says there is none once the registry's
/// first announcements are all in.
///
/// # Safety
/// On PipeWire's loop thread with its lock held.
unsafe fn show_best(shared: &Shared) {
    let (choice, enumerated) = {
        let graph = shared.graph();
        if graph.shown.is_some() {
            return;
        }
        (choose(&graph.nodes).cloned(), graph.enumerated)
    };
    let Some(node) = choice else {
        if enumerated {
            shared.set_status(Status::NoCamera);
        }
        return;
    };
    let Ok(properties) = CString::new(stream_properties(&node)) else {
        return;
    };
    let library = &shared.library;
    // SAFETY: the core is live and the loop locked; the hook and `shared`
    // outlive the stream, which `destroy_stream` ends first.
    unsafe {
        let stream = (library.stream_new)(
            shared.core,
            c"SeedDesk Camera".as_ptr(),
            (library.properties_new_string)(properties.as_ptr()),
        );
        if stream.is_null() {
            shared.set_status(Status::Stopped(
                "the camera stream could not be created".into(),
            ));
            return;
        }
        let mut hook = SpaHook::new();
        (library.stream_add_listener)(
            stream,
            &mut *hook,
            &STREAM_EVENTS,
            ptr::from_ref(shared).cast_mut().cast(),
        );
        {
            let mut graph = shared.graph();
            graph.stream = stream;
            graph.stream_hook = Some(hook);
            graph.shown = Some(node);
        }
        shared.set_status(Status::Starting);
        let offer = video::camera_enum_format().aligned();
        let params = [offer.as_ptr().cast::<SpaPod>()];
        let connected = (library.stream_connect)(
            stream,
            ffi::PW_DIRECTION_INPUT,
            ffi::PW_ID_ANY,
            ffi::PW_STREAM_FLAG_AUTOCONNECT | ffi::PW_STREAM_FLAG_MAP_BUFFERS,
            params.as_ptr(),
            1,
        );
        if connected < 0 {
            destroy_stream(shared);
            shared.set_status(Status::Stopped(
                "the camera stream could not connect".into(),
            ));
        }
    }
}

unsafe extern "C" fn on_global(
    data: *mut c_void,
    id: u32,
    _permissions: u32,
    kind: *const c_char,
    _version: u32,
    properties: *const ffi::SpaDict,
) {
    if kind.is_null() {
        return;
    }
    // SAFETY: `data` is the registered `Shared`; PipeWire passes a live type
    // string and dictionary for the length of the call.
    let (shared, kind, properties) = unsafe {
        (
            &*data.cast::<Shared>(),
            CStr::from_ptr(kind).to_string_lossy(),
            ffi::dictionary(properties, MAX_PROPERTIES),
        )
    };
    let Some(node) = camera_node(id, &kind, &properties) else {
        return;
    };
    {
        let mut graph = shared.graph();
        if graph.nodes.len() >= MAX_NODES || graph.nodes.iter().any(|known| known.id == id) {
            return;
        }
        graph.nodes.push(node);
    }
    // SAFETY: a registry callback runs on the loop thread with its lock.
    unsafe { show_best(shared) };
}

unsafe extern "C" fn on_global_remove(data: *mut c_void, id: u32) {
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    let shown = {
        let mut graph = shared.graph();
        graph.nodes.retain(|node| node.id != id);
        graph.shown.as_ref().is_some_and(|node| node.id == id)
    };
    if shown {
        // SAFETY: on the loop thread with its lock.
        unsafe {
            destroy_stream(shared);
            show_best(shared);
        }
    }
}

unsafe extern "C" fn on_core_done(data: *mut c_void, id: u32, seq: c_int) {
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    {
        let mut graph = shared.graph();
        if id != ffi::PW_ID_CORE || graph.first_sync != Some(seq) || graph.enumerated {
            return;
        }
        graph.enumerated = true;
    }
    // SAFETY: a core callback runs on the loop thread with its lock.
    unsafe { show_best(shared) };
}

unsafe extern "C" fn on_core_error(
    data: *mut c_void,
    id: u32,
    _seq: c_int,
    result: c_int,
    message: *const c_char,
) {
    if id != ffi::PW_ID_CORE {
        return;
    }
    // SAFETY: `data` is the registered `Shared`; the message is a C string.
    let (shared, message) = unsafe {
        (
            &*data.cast::<Shared>(),
            if message.is_null() {
                String::new()
            } else {
                CStr::from_ptr(message).to_string_lossy().into_owned()
            },
        )
    };
    shared.set_status(Status::Stopped(format!(
        "the camera connection ended ({result}): {message}"
    )));
}

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    if state == ffi::PW_STREAM_STATE_ERROR {
        let reason = if error.is_null() {
            "unknown".into()
        } else {
            // SAFETY: PipeWire passes a NUL-terminated error string.
            unsafe { CStr::from_ptr(error) }.to_string_lossy()
        };
        shared.set_status(Status::Stopped(format!(
            "the camera stream failed: {reason}"
        )));
    }
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const SpaPod) {
    if id != ffi::SPA_PARAM_FORMAT {
        return;
    }
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    let format = if param.is_null() {
        None
    } else {
        // SAFETY: `param` is a complete pod whose header states its body size.
        let words = unsafe {
            let size = (*param).size as usize + 8;
            std::slice::from_raw_parts(param.cast::<u32>(), size / 4)
        };
        video::negotiated(words)
    };
    let stream = {
        let mut graph = shared.graph();
        graph.format = format;
        graph.stream
    };
    if format.is_none() || stream.is_null() {
        return;
    }
    let buffers = buffers().aligned();
    let pointers = [buffers.as_ptr().cast::<SpaPod>()];
    // SAFETY: the stream is live and the lock is held by PipeWire's caller;
    // the pod outlives the call, which copies it.
    unsafe { (shared.library.stream_update_params)(stream, pointers.as_ptr(), 1) };
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    // SAFETY: `data` is the registered `Shared`.
    let shared = unsafe { &*data.cast::<Shared>() };
    let (stream, format) = {
        let graph = shared.graph();
        (graph.stream, graph.format)
    };
    if stream.is_null() {
        return;
    }
    // SAFETY: called on the loop thread for this live stream.
    let buffer = unsafe { (shared.library.stream_dequeue_buffer)(stream) };
    if buffer.is_null() {
        return;
    }
    if let Some(format) = format {
        let mut pixels = std::mem::take(
            &mut shared
                .published
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .spare,
        );
        // SAFETY: a dequeued buffer points at its spa_buffer, whose blocks
        // MAP_BUFFERS mapped for the length of this callback.
        let converted = unsafe { convert_buffer(&*(*buffer).buffer, format, &mut pixels) };
        shared.publish(|published| {
            if converted {
                published.latest = Some(Frame {
                    width: format.width,
                    height: format.height,
                    pixels,
                });
                published.status = Status::Showing;
                true
            } else {
                published.spare = pixels;
                false
            }
        });
    }
    // SAFETY: the buffer was dequeued from this stream above.
    unsafe { (shared.library.stream_queue_buffer)(stream, buffer) };
}

/// Converts one dequeued buffer: each plane in a block of its own when the
/// buffer has one per plane, otherwise every plane in its first block.
///
/// # Safety
/// `buffer` must be a mapped buffer PipeWire handed this callback.
unsafe fn convert_buffer(buffer: &ffi::SpaBuffer, format: VideoFormat, out: &mut Vec<u8>) -> bool {
    if buffer.datas.is_null() || buffer.n_datas == 0 {
        return false;
    }
    // SAFETY: the caller vouches for the buffer's blocks and their chunks.
    let blocks = unsafe { std::slice::from_raw_parts(buffer.datas, buffer.n_datas as usize) };
    let mut filled = Vec::with_capacity(blocks.len());
    for block in blocks.iter().take(format.planes()) {
        if block.data.is_null() || block.chunk.is_null() {
            return false;
        }
        // SAFETY: MAP_BUFFERS mapped `maxsize` bytes at `data`.
        let (mapped, chunk) = unsafe {
            (
                std::slice::from_raw_parts(block.data.cast::<u8>(), block.maxsize as usize),
                &*block.chunk,
            )
        };
        if chunk.flags & ffi::SPA_CHUNK_FLAG_CORRUPTED != 0 {
            return false;
        }
        let Some(bytes) = chunk_bytes(mapped, chunk.offset, chunk.size) else {
            return false;
        };
        filled.push((bytes, usize::try_from(chunk.stride.max(0)).unwrap_or(0)));
    }
    let planes = if filled.len() >= format.planes() && format.planes() > 1 {
        filled
            .iter()
            .map(|(bytes, stride)| Plane {
                bytes,
                stride: *stride,
            })
            .collect::<Vec<_>>()
    } else {
        let (bytes, stride) = filled[0];
        let Some(planes) = format.planes_in_block(bytes, stride) else {
            return false;
        };
        planes
    };
    format.convert(&planes, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn properties(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn only_video_sources_with_a_serial_are_cameras_to_show() {
        let camera = properties(&[
            ("media.class", "Video/Source"),
            ("media.role", "Camera"),
            ("object.serial", "77"),
        ]);
        assert_eq!(
            camera_node(40, ffi::PW_TYPE_INTERFACE_NODE, &camera),
            Some(Node {
                id: 40,
                serial: 77,
                camera: true
            })
        );
        let source = properties(&[("media.class", "Video/Source"), ("object.serial", "9")]);
        assert_eq!(
            camera_node(41, ffi::PW_TYPE_INTERFACE_NODE, &source),
            Some(Node {
                id: 41,
                serial: 9,
                camera: false
            })
        );
        for refused in [
            properties(&[("media.class", "Audio/Source"), ("object.serial", "1")]),
            properties(&[("media.class", "Video/Sink"), ("object.serial", "1")]),
            properties(&[("media.class", "Video/Source")]),
            properties(&[("media.class", "Video/Source"), ("object.serial", "x")]),
        ] {
            assert_eq!(camera_node(1, ffi::PW_TYPE_INTERFACE_NODE, &refused), None);
        }
        assert_eq!(camera_node(1, "PipeWire:Interface:Port", &camera), None);
    }

    #[test]
    fn a_declared_camera_is_chosen_before_another_video_source() {
        let source = Node {
            id: 3,
            serial: 30,
            camera: false,
        };
        let first = Node {
            id: 8,
            serial: 80,
            camera: true,
        };
        let second = Node {
            id: 5,
            serial: 50,
            camera: true,
        };
        assert_eq!(choose(&[]), None);
        assert_eq!(choose(std::slice::from_ref(&source)), Some(&source));
        assert_eq!(
            choose(&[source.clone(), first.clone(), second]),
            Some(&first)
        );
        assert!(stream_properties(&first).ends_with("target.object=80"));
        assert!(stream_properties(&first).contains("media.role=Camera"));
    }

    #[test]
    fn a_chunk_is_read_only_inside_its_block() {
        let mapped = [0_u8, 1, 2, 3, 4, 5, 6, 7];
        assert_eq!(chunk_bytes(&mapped, 2, 4), Some(&mapped[2..6]));
        assert_eq!(chunk_bytes(&mapped, 0, 8), Some(&mapped[..]));
        assert_eq!(chunk_bytes(&mapped, 6, 4), None);
        assert_eq!(chunk_bytes(&mapped, 0, 0), None);
        assert_eq!(chunk_bytes(&mapped, u32::MAX, 2), None);
    }

    #[test]
    fn buffers_ask_for_mappable_memory_and_a_few_of_them() {
        let pod = buffers();
        let object = crate::pod::Object::read(&pod.words).unwrap();
        let count = object
            .only(ffi::SPA_PARAM_BUFFERS_BUFFERS)
            .unwrap()
            .unwrap();
        assert_eq!(
            &count.body[..7],
            &[ffi::SPA_CHOICE_RANGE, 0, 4, ffi::SPA_TYPE_INT, 4, 2, 8]
        );
        let kinds = object
            .only(ffi::SPA_PARAM_BUFFERS_DATA_TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(kinds.body[4], 0b110);
    }

    #[test]
    fn a_buffer_of_one_block_or_of_one_block_per_plane_is_converted() {
        let format = VideoFormat {
            format: ffi::SPA_VIDEO_FORMAT_NV12,
            width: 2,
            height: 2,
        };
        // One block: two luma rows padded to four bytes, one chroma row, at
        // an offset into the block as a chunk may place them.
        let mut whole = vec![0xAA_u8, 0xAA, 235, 16, 0, 0, 16, 235, 0, 0, 128, 128, 0, 0];
        let mut chunk = ffi::SpaChunk {
            offset: 2,
            size: 10,
            stride: 4,
            flags: 0,
        };
        let mut data = ffi::SpaData {
            kind: ffi::SPA_DATA_MEM_PTR,
            flags: 0,
            fd: -1,
            mapoffset: 0,
            maxsize: whole.len() as u32,
            data: whole.as_mut_ptr().cast(),
            chunk: &mut chunk,
        };
        let buffer = ffi::SpaBuffer {
            n_metas: 0,
            n_datas: 1,
            metas: ptr::null_mut(),
            datas: &mut data,
        };
        let mut out = Vec::new();
        // SAFETY: a buffer of live test memory.
        assert!(unsafe { convert_buffer(&buffer, format, &mut out) });
        let (white, black) = ([255_u8, 255, 255, 255], [0_u8, 0, 0, 255]);
        assert_eq!(out, [white, black, black, white].concat());

        let mut luma = vec![235_u8, 16, 16, 235];
        let mut chroma = vec![128_u8, 128];
        let mut luma_chunk = ffi::SpaChunk {
            offset: 0,
            size: 4,
            stride: 2,
            flags: 0,
        };
        let mut chroma_chunk = ffi::SpaChunk {
            offset: 0,
            size: 2,
            stride: 2,
            flags: 0,
        };
        let mut blocks = [
            ffi::SpaData {
                kind: ffi::SPA_DATA_MEM_PTR,
                flags: 0,
                fd: -1,
                mapoffset: 0,
                maxsize: 4,
                data: luma.as_mut_ptr().cast(),
                chunk: &mut luma_chunk,
            },
            ffi::SpaData {
                kind: ffi::SPA_DATA_MEM_PTR,
                flags: 0,
                fd: -1,
                mapoffset: 0,
                maxsize: 2,
                data: chroma.as_mut_ptr().cast(),
                chunk: &mut chroma_chunk,
            },
        ];
        let buffer = ffi::SpaBuffer {
            n_metas: 0,
            n_datas: 2,
            metas: ptr::null_mut(),
            datas: blocks.as_mut_ptr(),
        };
        // SAFETY: as above.
        assert!(unsafe { convert_buffer(&buffer, format, &mut out) });
        assert_eq!(out, [white, black, black, white].concat());

        chunk.flags = ffi::SPA_CHUNK_FLAG_CORRUPTED;
        data.chunk = &mut chunk;
        let buffer = ffi::SpaBuffer {
            n_metas: 0,
            n_datas: 1,
            metas: ptr::null_mut(),
            datas: &mut data,
        };
        // SAFETY: as above.
        assert!(!unsafe { convert_buffer(&buffer, format, &mut out) });
    }
}
