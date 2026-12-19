//! The libpipewire calls SeedDesk makes, resolved at run time, and the C
//! layouts they are made with.
//!
//! Every constant and layout here is copied from PipeWire 1.0's public
//! headers, named after them, so a reader can check each against its source.
//! Calls the headers make through inline functions — a core's registry, a
//! proxy's listener — go through the interface method tables those inline
//! functions read, exactly as they do.

use std::ffi::{c_char, c_int, c_void, CStr};

pub const LIBRARY: &CStr = c"libpipewire-0.3.so.0";

// spa/utils/type.h
pub const SPA_TYPE_ID: u32 = 3;
pub const SPA_TYPE_INT: u32 = 4;
pub const SPA_TYPE_RECTANGLE: u32 = 10;
pub const SPA_TYPE_FRACTION: u32 = 11;
pub const SPA_TYPE_OBJECT: u32 = 15;
pub const SPA_TYPE_CHOICE: u32 = 19;
pub const SPA_TYPE_OBJECT_FORMAT: u32 = 0x40003;
pub const SPA_TYPE_OBJECT_PARAM_BUFFERS: u32 = 0x40004;
pub const SPA_TYPE_OBJECT_PARAM_META: u32 = 0x40005;
// spa/param/param.h
pub const SPA_PARAM_ENUM_FORMAT: u32 = 3;
pub const SPA_PARAM_FORMAT: u32 = 4;
pub const SPA_PARAM_BUFFERS: u32 = 5;
pub const SPA_PARAM_META: u32 = 6;
// spa/param/format.h
pub const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
pub const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
pub const SPA_FORMAT_VIDEO_FORMAT: u32 = 0x20001;
pub const SPA_FORMAT_VIDEO_SIZE: u32 = 0x20003;
pub const SPA_FORMAT_VIDEO_FRAMERATE: u32 = 0x20004;
pub const SPA_FORMAT_VIDEO_COLOR_RANGE: u32 = 0x2000c;
pub const SPA_FORMAT_VIDEO_COLOR_MATRIX: u32 = 0x2000d;
pub const SPA_FORMAT_VIDEO_TRANSFER_FUNCTION: u32 = 0x2000e;
pub const SPA_FORMAT_VIDEO_COLOR_PRIMARIES: u32 = 0x2000f;
pub const SPA_MEDIA_TYPE_VIDEO: u32 = 2;
pub const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;
// spa/param/video/raw.h, whose numbering follows GStreamer's.
pub const SPA_VIDEO_FORMAT_I420: u32 = 2;
pub const SPA_VIDEO_FORMAT_YUY2: u32 = 4;
pub const SPA_VIDEO_FORMAT_UYVY: u32 = 5;
pub const SPA_VIDEO_FORMAT_RGBX: u32 = 7;
pub const SPA_VIDEO_FORMAT_BGRX: u32 = 8;
pub const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
pub const SPA_VIDEO_FORMAT_BGRA: u32 = 12;
pub const SPA_VIDEO_FORMAT_RGB: u32 = 15;
pub const SPA_VIDEO_FORMAT_BGR: u32 = 16;
pub const SPA_VIDEO_FORMAT_NV12: u32 = 23;
// PipeWire 1.0 spa/param/video/color.h: RGB is the identity matrix;
// sRGB shares BT.709 primaries, but has its own transfer function.
// https://gitlab.freedesktop.org/pipewire/pipewire/-/blob/1.0.0/spa/include/spa/param/video/color.h
pub const SPA_VIDEO_COLOR_RANGE_0_255: u32 = 1;
pub const SPA_VIDEO_COLOR_MATRIX_RGB: u32 = 1;
pub const SPA_VIDEO_TRANSFER_SRGB: u32 = 7;
pub const SPA_VIDEO_COLOR_PRIMARIES_BT709: u32 = 1;
// spa/param/buffers.h
pub const SPA_PARAM_BUFFERS_BUFFERS: u32 = 1;
pub const SPA_PARAM_BUFFERS_BLOCKS: u32 = 2;
pub const SPA_PARAM_BUFFERS_SIZE: u32 = 3;
pub const SPA_PARAM_BUFFERS_STRIDE: u32 = 4;
pub const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;
pub const SPA_PARAM_META_TYPE: u32 = 1;
pub const SPA_PARAM_META_SIZE: u32 = 2;
// spa/buffer/meta.h
pub const SPA_META_HEADER: u32 = 1;
// spa/pod/pod.h
pub const SPA_CHOICE_NONE: u32 = 0;
pub const SPA_CHOICE_RANGE: u32 = 1;
pub const SPA_CHOICE_ENUM: u32 = 3;
pub const SPA_CHOICE_FLAGS: u32 = 4;
// spa/buffer/buffer.h
pub const SPA_DATA_MEM_PTR: u32 = 1;
pub const SPA_DATA_MEM_FD: u32 = 2;
pub const SPA_CHUNK_FLAG_CORRUPTED: i32 = 1;
// pipewire/stream.h
pub const PW_DIRECTION_INPUT: c_int = 0;
pub const PW_DIRECTION_OUTPUT: c_int = 1;
pub const PW_ID_ANY: u32 = 0xffff_ffff; // theme-ratchet: content (an identifier, not a colour)
pub const PW_ID_CORE: u32 = 0;
pub const PW_STREAM_FLAG_AUTOCONNECT: c_int = 1;
pub const PW_STREAM_FLAG_MAP_BUFFERS: c_int = 1 << 2;
pub const PW_STREAM_FLAG_DRIVER: c_int = 1 << 3;
pub const PW_STREAM_STATE_ERROR: c_int = -1;
pub const PW_STREAM_STATE_UNCONNECTED: c_int = 0;
pub const PW_STREAM_STATE_STREAMING: c_int = 3;
pub const PW_VERSION_STREAM_EVENTS: u32 = 2;
// pipewire/core.h
pub const PW_TYPE_INTERFACE_NODE: &str = "PipeWire:Interface:Node";
pub const PW_TYPE_INTERFACE_NODE_C: &CStr = c"PipeWire:Interface:Node";
pub const PW_TYPE_INTERFACE_LINK_C: &CStr = c"PipeWire:Interface:Link";
pub const PW_TYPE_INTERFACE_CLIENT_C: &CStr = c"PipeWire:Interface:Client";
pub const PW_PROTOCOL_NATIVE_C: &CStr = c"PipeWire:Protocol:Native";
pub const PW_VERSION_REGISTRY: u32 = 3;
pub const PW_VERSION_NODE: u32 = 3;
pub const PW_VERSION_CLIENT: u32 = 3;
pub const PW_VERSION_REGISTRY_EVENTS: u32 = 0;
pub const PW_VERSION_CORE_EVENTS: u32 = 0;
pub const PW_VERSION_NODE_EVENTS: u32 = 0;
pub const PW_VERSION_PROXY_EVENTS: u32 = 0;
// pipewire/node.h
pub const PW_NODE_CHANGE_MASK_STATE: u64 = 1 << 2;
pub const PW_NODE_CHANGE_MASK_PROPS: u64 = 1 << 3;

#[repr(C)]
pub struct SpaPod {
    pub size: u32,
    pub kind: u32,
}

#[repr(C)]
pub struct SpaChunk {
    pub offset: u32,
    pub size: u32,
    pub stride: i32,
    pub flags: i32,
}

#[repr(C)]
pub struct SpaData {
    pub kind: u32,
    pub flags: u32,
    pub fd: i64,
    pub mapoffset: u32,
    pub maxsize: u32,
    pub data: *mut c_void,
    pub chunk: *mut SpaChunk,
}

#[repr(C)]
pub struct SpaMeta {
    pub kind: u32,
    pub size: u32,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct SpaMetaHeader {
    pub flags: u32,
    pub offset: u32,
    pub pts: i64,
    pub dts_offset: i64,
    pub seq: u64,
}

#[repr(C)]
pub struct SpaBuffer {
    pub n_metas: u32,
    pub n_datas: u32,
    pub metas: *mut SpaMeta,
    pub datas: *mut SpaData,
}

/// The leading member of `struct pw_buffer`, the only one read here.
#[repr(C)]
pub struct PwBuffer {
    pub buffer: *mut SpaBuffer,
}

#[repr(C)]
pub struct SpaDictItem {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct SpaDict {
    pub flags: u32,
    pub n_items: u32,
    pub items: *const SpaDictItem,
}

/// `struct spa_list`, `struct spa_callbacks` and `struct spa_hook`: the
/// listener record a caller owns while it is registered. Zeroed memory is
/// the unregistered state the headers start from.
#[repr(C)]
pub struct SpaList {
    pub next: *mut SpaList,
    pub prev: *mut SpaList,
}

#[repr(C)]
pub struct SpaCallbacks {
    pub funcs: *const c_void,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct SpaHook {
    pub link: SpaList,
    pub cb: SpaCallbacks,
    pub removed: Option<unsafe extern "C" fn(*mut SpaHook)>,
    pub private: *mut c_void,
}

impl SpaHook {
    pub const fn empty() -> Self {
        Self {
            link: SpaList {
                next: std::ptr::null_mut(),
                prev: std::ptr::null_mut(),
            },
            cb: SpaCallbacks {
                funcs: std::ptr::null(),
                data: std::ptr::null_mut(),
            },
            removed: None,
            private: std::ptr::null_mut(),
        }
    }

    pub fn new() -> Box<Self> {
        Box::new(Self::empty())
    }
}

impl Default for SpaHook {
    fn default() -> Self {
        Self::empty()
    }
}

/// `spa_hook_remove`, an inline function of `spa/utils/hook.h`: unlinks the
/// hook from whatever list holds it, which is safe on one never registered.
///
/// # Safety
/// `hook` must be a live hook, and its list's other members live, with the
/// loop that calls through that list not running concurrently.
pub unsafe fn hook_remove(hook: *mut SpaHook) {
    // SAFETY: the caller vouches for the hook and its neighbours.
    unsafe {
        let link = &mut (*hook).link;
        if !link.prev.is_null() {
            (*link.prev).next = link.next;
            (*link.next).prev = link.prev;
            link.next = std::ptr::null_mut();
            link.prev = std::ptr::null_mut();
        }
        if let Some(removed) = (*hook).removed {
            removed(hook);
        }
    }
}

/// `struct spa_interface`: what a core or a registry pointer points at.
#[repr(C)]
pub struct SpaInterface {
    pub kind: *const c_char,
    pub version: u32,
    pub cb: SpaCallbacks,
}

/// The leading fields of `struct pw_core_info`, as far as server cookie.
#[repr(C)]
pub struct PwCoreInfo {
    pub id: u32,
    pub cookie: u32,
}

/// The methods of `struct pw_core_methods` this client calls, in their
/// declared order; the ones after `get_registry` are never reached through
/// this layout.
#[repr(C)]
pub struct CoreMethods {
    pub version: u32,
    pub add_listener: Option<
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const CoreEvents, *mut c_void) -> c_int,
    >,
    pub hello: Callback,
    pub sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pub pong: Callback,
    pub error: Callback,
    pub get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut c_void>,
}

/// `struct pw_core_events` at version 0.
#[repr(C)]
pub struct CoreEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const PwCoreInfo)>,
    pub done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    pub ping: Callback,
    pub error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    pub remove_id: Callback,
    pub bound_id: Callback,
    pub add_mem: Callback,
    pub remove_mem: Callback,
}

/// `struct pw_registry_methods`, as far as `bind`.
#[repr(C)]
pub struct RegistryMethods {
    pub version: u32,
    pub add_listener: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut SpaHook,
            *const RegistryEvents,
            *mut c_void,
        ) -> c_int,
    >,
    pub bind:
        Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32, usize) -> *mut c_void>,
}

/// `struct pw_registry_events` at version 0.
#[repr(C)]
pub struct RegistryEvents {
    pub version: u32,
    pub global:
        Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_char, u32, *const SpaDict)>,
    pub global_remove: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

#[repr(C)]
pub struct PwNodeInfo {
    pub id: u32,
    pub max_input_ports: u32,
    pub max_output_ports: u32,
    pub change_mask: u64,
    pub input_ports: u32,
    pub output_ports: u32,
    pub state: c_int,
    pub error: *const c_char,
    pub props: *const SpaDict,
    pub params: *mut c_void,
    pub n_params: u32,
}

/// `struct pw_node_events` at version 0.
#[repr(C)]
pub struct NodeEvents {
    pub version: u32,
    pub info: Option<unsafe extern "C" fn(*mut c_void, *const PwNodeInfo)>,
    pub param: Callback,
}

/// `struct pw_proxy_events` at version 0.
#[repr(C)]
pub struct ProxyEvents {
    pub version: u32,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub bound: Callback,
    pub removed: Option<unsafe extern "C" fn(*mut c_void)>,
    pub done: Callback,
    pub error: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
}

#[repr(C)]
pub struct PwLoop {
    pub system: *mut c_void,
    pub loop_: *mut c_void,
    pub control: *mut SpaInterface,
    pub utils: *mut c_void,
}

/// `struct spa_loop_control_methods`, as far as `iterate`.
#[repr(C)]
pub struct LoopMethods {
    pub version: u32,
    pub get_fd: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub add_hook: Callback,
    pub enter: Option<unsafe extern "C" fn(*mut c_void)>,
    pub leave: Option<unsafe extern "C" fn(*mut c_void)>,
    pub iterate: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
}

pub type Callback = Option<unsafe extern "C" fn()>;

/// `struct pw_stream_events` at version 2.
#[repr(C)]
pub struct StreamEvents {
    pub version: u32,
    pub destroy: Callback,
    pub state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    pub control_info: Callback,
    pub io_changed: Callback,
    pub param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const SpaPod)>,
    pub add_buffer: Callback,
    pub remove_buffer: Callback,
    pub process: Option<unsafe extern "C" fn(*mut c_void)>,
    pub drained: Callback,
    pub command: Callback,
    pub trigger_done: Callback,
}

impl StreamEvents {
    pub const fn none() -> Self {
        Self {
            version: PW_VERSION_STREAM_EVENTS,
            destroy: None,
            state_changed: None,
            control_info: None,
            io_changed: None,
            param_changed: None,
            add_buffer: None,
            remove_buffer: None,
            process: None,
            drained: None,
            command: None,
            trigger_done: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    Unavailable,
    MissingSymbol(&'static CStr),
}

pub struct Library {
    pub init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pub loop_new: unsafe extern "C" fn(*const SpaDict) -> *mut PwLoop,
    pub loop_destroy: unsafe extern "C" fn(*mut PwLoop),
    pub thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void,
    pub thread_loop_get_loop: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub thread_loop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub thread_loop_lock: unsafe extern "C" fn(*mut c_void),
    pub thread_loop_unlock: unsafe extern "C" fn(*mut c_void),
    pub thread_loop_signal: unsafe extern "C" fn(*mut c_void, bool),
    pub thread_loop_get_time: unsafe extern "C" fn(*mut c_void, *mut libc::timespec, i64) -> c_int,
    pub thread_loop_timed_wait_full:
        unsafe extern "C" fn(*mut c_void, *const libc::timespec) -> c_int,
    pub thread_loop_stop: unsafe extern "C" fn(*mut c_void),
    pub thread_loop_destroy: unsafe extern "C" fn(*mut c_void),
    pub properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub properties_free: unsafe extern "C" fn(*mut c_void),
    pub context_new: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    pub context_find_protocol: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub context_connect_fd:
        unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void,
    pub context_destroy: unsafe extern "C" fn(*mut c_void),
    pub core_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub core_steal_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub proxy_add_listener:
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const ProxyEvents, *mut c_void),
    pub proxy_add_object_listener:
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const c_void, *mut c_void),
    pub proxy_destroy: unsafe extern "C" fn(*mut c_void),
    pub proxy_get_id: unsafe extern "C" fn(*mut c_void) -> u32,
    pub stream_new: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void,
    pub stream_new_simple: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_void,
        *const StreamEvents,
        *mut c_void,
    ) -> *mut c_void,
    pub stream_add_listener:
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const StreamEvents, *mut c_void),
    pub stream_connect:
        unsafe extern "C" fn(*mut c_void, c_int, u32, c_int, *const *const SpaPod, u32) -> c_int,
    pub stream_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub stream_update_params: unsafe extern "C" fn(*mut c_void, *const *const SpaPod, u32) -> c_int,
    pub stream_dequeue_buffer: unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer,
    pub stream_queue_buffer: unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int,
    pub stream_trigger_process: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub stream_destroy: unsafe extern "C" fn(*mut c_void),
}

/// A resolved symbol as the function pointer type its field declares.
///
/// # Safety
/// `address` must be the named libpipewire function, and `F` its exact
/// signature.
unsafe fn function<F: Copy>(address: *mut c_void) -> F {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: the caller names a function pointer type of pointer size for
    // the function at `address`.
    unsafe { std::mem::transmute_copy(&address) }
}

impl Library {
    /// Loads `libpipewire` and resolves all FFI symbols, distinguishing `LoadError::Unavailable`
    /// from `LoadError::MissingSymbol`. The `dlopen` handle stays loaded for the process lifetime.
    pub fn load_detailed() -> Result<Self, LoadError> {
        // SAFETY: a constant library name; RTLD_LOCAL keeps its symbols out
        // of this process's global namespace.
        let handle = unsafe { libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(LoadError::Unavailable);
        }
        let symbol = |name: &'static CStr| -> Result<*mut c_void, LoadError> {
            // SAFETY: `handle` is a live library handle; `name` is a C string.
            let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
            if address.is_null() {
                Err(LoadError::MissingSymbol(name))
            } else {
                Ok(address)
            }
        };
        // SAFETY: every field's type matches its symbol's PipeWire 1.0 header
        // declaration; the library is never unloaded.
        unsafe {
            Ok(Self {
                init: function(symbol(c"pw_init")?),
                loop_new: function(symbol(c"pw_loop_new")?),
                loop_destroy: function(symbol(c"pw_loop_destroy")?),
                thread_loop_new: function(symbol(c"pw_thread_loop_new")?),
                thread_loop_get_loop: function(symbol(c"pw_thread_loop_get_loop")?),
                thread_loop_start: function(symbol(c"pw_thread_loop_start")?),
                thread_loop_lock: function(symbol(c"pw_thread_loop_lock")?),
                thread_loop_unlock: function(symbol(c"pw_thread_loop_unlock")?),
                thread_loop_signal: function(symbol(c"pw_thread_loop_signal")?),
                thread_loop_get_time: function(symbol(c"pw_thread_loop_get_time")?),
                thread_loop_timed_wait_full: function(symbol(c"pw_thread_loop_timed_wait_full")?),
                thread_loop_stop: function(symbol(c"pw_thread_loop_stop")?),
                thread_loop_destroy: function(symbol(c"pw_thread_loop_destroy")?),
                properties_new_string: function(symbol(c"pw_properties_new_string")?),
                properties_free: function(symbol(c"pw_properties_free")?),
                context_new: function(symbol(c"pw_context_new")?),
                context_find_protocol: function(symbol(c"pw_context_find_protocol")?),
                context_connect_fd: function(symbol(c"pw_context_connect_fd")?),
                context_destroy: function(symbol(c"pw_context_destroy")?),
                core_disconnect: function(symbol(c"pw_core_disconnect")?),
                core_steal_fd: function(symbol(c"pw_core_steal_fd")?),
                proxy_add_listener: function(symbol(c"pw_proxy_add_listener")?),
                proxy_add_object_listener: function(symbol(c"pw_proxy_add_object_listener")?),
                proxy_destroy: function(symbol(c"pw_proxy_destroy")?),
                proxy_get_id: function(symbol(c"pw_proxy_get_id")?),
                stream_new: function(symbol(c"pw_stream_new")?),
                stream_new_simple: function(symbol(c"pw_stream_new_simple")?),
                stream_add_listener: function(symbol(c"pw_stream_add_listener")?),
                stream_connect: function(symbol(c"pw_stream_connect")?),
                stream_disconnect: function(symbol(c"pw_stream_disconnect")?),
                stream_update_params: function(symbol(c"pw_stream_update_params")?),
                stream_dequeue_buffer: function(symbol(c"pw_stream_dequeue_buffer")?),
                stream_queue_buffer: function(symbol(c"pw_stream_queue_buffer")?),
                stream_trigger_process: function(symbol(c"pw_stream_trigger_process")?),
                stream_destroy: function(symbol(c"pw_stream_destroy")?),
            })
        }
    }

    pub fn load() -> Result<Self, String> {
        Self::load_detailed().map_err(|error| match error {
            LoadError::Unavailable => "libpipewire-0.3 could not be loaded".to_owned(),
            LoadError::MissingSymbol(name) => {
                format!("libpipewire-0.3 has no {}", name.to_string_lossy())
            }
        })
    }
}

/// `pw_core_get_registry`, an inline function of `pipewire/core.h`.
///
/// # Safety
/// `core` must be a live core this thread may call, with the loop locked.
pub unsafe fn core_get_registry(core: *mut c_void) -> *mut c_void {
    // SAFETY: a core is a proxy whose first member is its interface, as the
    // header's cast assumes.
    unsafe {
        let interface = &*core.cast::<SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<CoreMethods>();
        match methods.get_registry {
            Some(get_registry) => get_registry(interface.cb.data, PW_VERSION_REGISTRY, 0),
            None => std::ptr::null_mut(),
        }
    }
}

/// `pw_core_add_listener`, an inline function of `pipewire/core.h`.
///
/// # Safety
/// `core` must be live and the loop locked; `hook`, `events` and `data` must
/// outlive the registration.
pub unsafe fn core_add_listener(
    core: *mut c_void,
    hook: *mut SpaHook,
    events: *const CoreEvents,
    data: *mut c_void,
) -> c_int {
    // SAFETY: as `core_get_registry`.
    unsafe {
        let interface = &*core.cast::<SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<CoreMethods>();
        match methods.add_listener {
            Some(add) => add(interface.cb.data, hook, events, data),
            None => -libc::ENOTSUP,
        }
    }
}

/// `pw_core_sync`, an inline function of `pipewire/core.h`.
///
/// # Safety
/// `core` must be a live core this thread may call, with the loop locked.
pub unsafe fn core_sync(core: *mut c_void, id: u32, seq: c_int) -> c_int {
    // SAFETY: as `core_get_registry`.
    unsafe {
        let interface = &*core.cast::<SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<CoreMethods>();
        match methods.sync {
            Some(sync) => sync(interface.cb.data, id, seq),
            None => -libc::ENOTSUP,
        }
    }
}

/// `pw_registry_add_listener`, an inline function of `pipewire/core.h`.
///
/// # Safety
/// As [`core_add_listener`], for a live registry.
pub unsafe fn registry_add_listener(
    registry: *mut c_void,
    hook: *mut SpaHook,
    events: *const RegistryEvents,
    data: *mut c_void,
) -> c_int {
    // SAFETY: a registry is a proxy whose first member is its interface.
    unsafe {
        let interface = &*registry.cast::<SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<RegistryMethods>();
        match methods.add_listener {
            Some(add) => add(interface.cb.data, hook, events, data),
            None => -libc::ENOTSUP,
        }
    }
}

/// `pw_registry_bind`, an inline function of `pipewire/core.h`.
///
/// # Safety
/// `registry` must be a live registry this thread may call, with the loop
/// locked; `kind` must be a NUL-terminated C string.
pub unsafe fn registry_bind(
    registry: *mut c_void,
    id: u32,
    kind: *const c_char,
    version: u32,
) -> *mut c_void {
    // SAFETY: as `registry_add_listener`.
    unsafe {
        let interface = &*registry.cast::<SpaInterface>();
        let methods = &*interface.cb.funcs.cast::<RegistryMethods>();
        match methods.bind {
            Some(bind) => bind(interface.cb.data, id, kind, version, 0),
            None => std::ptr::null_mut(),
        }
    }
}

/// Looks up one key in a callback dictionary, rejecting the dictionary if
/// `max_items` is exceeded.
///
/// # Safety
/// `dict` must be null or a live dictionary whose strings outlive `'a`.
pub unsafe fn dict_value<'a>(
    dict: *const SpaDict,
    key: &CStr,
    max_items: Option<usize>,
) -> Option<&'a CStr> {
    if dict.is_null() {
        return None;
    }
    // SAFETY: the caller vouches for the dictionary and its items.
    unsafe {
        let dict = &*dict;
        if dict.n_items == 0
            || dict.items.is_null()
            || max_items.is_some_and(|max| dict.n_items as usize > max)
        {
            return None;
        }
        for item in std::slice::from_raw_parts(dict.items, dict.n_items as usize) {
            if !item.key.is_null() && !item.value.is_null() && CStr::from_ptr(item.key) == key {
                return Some(CStr::from_ptr(item.value));
            }
        }
    }
    None
}

/// Reads a dictionary PipeWire handed a callback into owned pairs, keeping at
/// most `limit` of them; entries that are not text are skipped.
///
/// # Safety
/// `dict` must be null or a live dictionary for the length of the call.
pub unsafe fn dictionary(dict: *const SpaDict, limit: usize) -> Vec<(String, String)> {
    if dict.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller vouches for the dictionary and its items.
    unsafe {
        let dict = &*dict;
        if dict.items.is_null() {
            return Vec::new();
        }
        std::slice::from_raw_parts(dict.items, dict.n_items as usize)
            .iter()
            .take(limit)
            .filter(|item| !item.key.is_null() && !item.value.is_null())
            .map(|item| {
                (
                    CStr::from_ptr(item.key).to_string_lossy().into_owned(),
                    CStr::from_ptr(item.value).to_string_lossy().into_owned(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_headers_on_this_platform() {
        // Sizes a mismatched declaration would change: the headers' structs
        // on a 64-bit Linux build of PipeWire 1.0.
        assert_eq!(std::mem::size_of::<SpaHook>(), 48);
        assert_eq!(std::mem::size_of::<SpaInterface>(), 32);
        assert_eq!(std::mem::size_of::<SpaData>(), 40);
        assert_eq!(std::mem::size_of::<SpaChunk>(), 16);
        assert_eq!(std::mem::size_of::<SpaBuffer>(), 24);
        assert_eq!(std::mem::size_of::<SpaDict>(), 16);
        assert_eq!(std::mem::size_of::<SpaMetaHeader>(), 32);
        assert_eq!(std::mem::size_of::<PwCoreInfo>(), 8);
        assert_eq!(std::mem::size_of::<PwLoop>(), 32);
        assert_eq!(std::mem::offset_of!(StreamEvents, process), 8 * 8);
        assert_eq!(std::mem::offset_of!(CoreEvents, error), 4 * 8);
        assert_eq!(std::mem::offset_of!(CoreMethods, sync), 3 * 8);
        assert_eq!(std::mem::offset_of!(CoreMethods, get_registry), 6 * 8);
        assert_eq!(std::mem::offset_of!(RegistryMethods, bind), 2 * 8);
        assert_eq!(std::mem::offset_of!(RegistryEvents, global_remove), 2 * 8);
        assert_eq!(std::mem::offset_of!(PwNodeInfo, props), 48);
        assert_eq!(std::mem::offset_of!(NodeEvents, param), 2 * 8);
        assert_eq!(std::mem::offset_of!(ProxyEvents, error), 5 * 8);
        assert_eq!(std::mem::offset_of!(LoopMethods, iterate), 5 * 8);
    }

    #[test]
    fn removing_an_unregistered_hook_changes_nothing() {
        let mut hook = SpaHook::new();
        // SAFETY: a fresh hook in no list.
        unsafe { hook_remove(&mut *hook) };
        assert!(hook.link.next.is_null() && hook.link.prev.is_null());
    }

    #[test]
    fn a_registered_hook_is_unlinked_from_its_neighbours() {
        let mut head = Box::new(SpaList {
            next: std::ptr::null_mut(),
            prev: std::ptr::null_mut(),
        });
        let head_ptr: *mut SpaList = &mut *head;
        let mut hook = SpaHook::new();
        let link: *mut SpaList = &mut hook.link;
        head.next = link;
        head.prev = link;
        hook.link.next = head_ptr;
        hook.link.prev = head_ptr;
        // SAFETY: a list of the head and this one hook.
        unsafe { hook_remove(&mut *hook) };
        assert_eq!(head.next, head_ptr);
        assert_eq!(head.prev, head_ptr);
    }

    #[test]
    fn dictionaries_are_read_into_bounded_owned_pairs() {
        let keys = [c"media.class", c"object.serial", c"ignored"];
        let values = [c"Video/Source", c"42", c"x"];
        let items = keys
            .iter()
            .zip(values)
            .map(|(key, value)| SpaDictItem {
                key: key.as_ptr(),
                value: value.as_ptr(),
            })
            .chain(std::iter::once(SpaDictItem {
                key: c"no value".as_ptr(),
                value: std::ptr::null(),
            }))
            .collect::<Vec<_>>();
        let dict = SpaDict {
            flags: 0,
            n_items: items.len() as u32,
            items: items.as_ptr(),
        };
        // SAFETY: a dictionary of live C strings.
        let read = unsafe { dictionary(&dict, 2) };
        assert_eq!(
            read,
            [
                ("media.class".to_owned(), "Video/Source".to_owned()),
                ("object.serial".to_owned(), "42".to_owned())
            ]
        );
        // SAFETY: null is accepted.
        assert!(unsafe { dictionary(std::ptr::null(), 8) }.is_empty());
        // SAFETY: a dictionary of live C strings.
        assert_eq!(
            unsafe { dict_value(&dict, c"object.serial", Some(4)) },
            Some(c"42")
        );
        // SAFETY: rejects dictionaries larger than the caller's cap.
        assert_eq!(
            unsafe { dict_value(&dict, c"object.serial", Some(2)) },
            None
        );
        // SAFETY: uncapped lookup reads past 2 items and ignores null values.
        assert_eq!(unsafe { dict_value(&dict, c"ignored", None) }, Some(c"x"));
        assert_eq!(unsafe { dict_value(&dict, c"no value", None) }, None);
        // SAFETY: null is accepted, as is an empty dictionary with null items.
        assert_eq!(
            unsafe { dict_value(std::ptr::null(), c"media.class", None) },
            None
        );
        let empty = SpaDict {
            flags: 0,
            n_items: 0,
            items: std::ptr::null(),
        };
        assert_eq!(unsafe { dict_value(&empty, c"media.class", Some(4)) }, None);
        assert_eq!(unsafe { dict_value(&empty, c"media.class", None) }, None);
    }
}
