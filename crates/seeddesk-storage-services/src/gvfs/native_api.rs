//! Handwritten bindings to public distribution GLib/GIO ABI; no upstream code is embedded.
use super::*;
use libc::{c_char, c_int, c_void};
use std::ffi::{CStr, CString};
pub(in crate::gvfs) type Ptr = *mut c_void;
pub(in crate::gvfs) type Async = unsafe extern "C" fn(Ptr, Ptr, Ptr);
#[repr(C)]
pub(in crate::gvfs) struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}
#[repr(C)]
pub(in crate::gvfs) struct GList {
    pub data: Ptr,
    pub next: *mut GList,
    pub prev: *mut GList,
}
macro_rules! api {
    ($($name:ident: $ty:ty),* $(,)?) => {
        pub(in crate::gvfs) struct Api { _library: usize, $(pub $name: $ty),* }
        impl Api { pub fn load() -> Result<Arc<Self>, Failure> {
            // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
            let h = unsafe { libc::dlopen(c"libgio-2.0.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if h.is_null() { return Err(Failure::new(FailureKind::MissingPackage, "The GLib/GIO system libraries are unavailable.")); }
            unsafe fn symbol<F: Copy>(h: Ptr, name: &str) -> Result<F, Failure> {
                let name = CString::new(name).unwrap();
                // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
                let p = unsafe { libc::dlsym(h, name.as_ptr()) };
                if p.is_null() { return Err(Failure::new(FailureKind::MissingPackage, format!("The installed GLib/GIO libraries lack the required operation {}.", name.to_string_lossy()))); }
                assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<Ptr>());
                // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
                Ok(unsafe { std::mem::transmute_copy(&p) })
            }
            // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
            Ok(Arc::new(Self { _library: h as usize, $($name: unsafe { symbol(h, stringify!($name))? }),* }))
        } }
    }
}
api! {
    g_object_unref: unsafe extern "C" fn(Ptr),
    g_object_ref: unsafe extern "C" fn(Ptr) -> Ptr,
    g_free: unsafe extern "C" fn(Ptr),
    g_list_free: unsafe extern "C" fn(*mut GList),
    g_dbus_error_new_for_dbus_error: unsafe extern "C" fn(*const c_char, *const c_char) -> *mut GError,
    g_error_free: unsafe extern "C" fn(*mut GError),
    g_quark_to_string: unsafe extern "C" fn(u32) -> *const c_char,
    g_quark_try_string: unsafe extern "C" fn(*const c_char) -> u32,
    g_child_watch_add: unsafe extern "C" fn(libc::pid_t, unsafe extern "C" fn(libc::pid_t, c_int, Ptr), Ptr) -> u32,
    g_io_error_quark: unsafe extern "C" fn() -> u32,
    g_volume_monitor_get: unsafe extern "C" fn() -> Ptr,
    g_volume_monitor_get_volumes: unsafe extern "C" fn(Ptr) -> *mut GList,
    g_volume_get_activation_root: unsafe extern "C" fn(Ptr) -> Ptr,
    g_volume_get_identifier: unsafe extern "C" fn(Ptr, *const c_char) -> *mut c_char,
    g_volume_get_name: unsafe extern "C" fn(Ptr) -> *mut c_char,
    g_volume_can_mount: unsafe extern "C" fn(Ptr) -> c_int,
    g_volume_get_mount: unsafe extern "C" fn(Ptr) -> Ptr,
    g_volume_mount: unsafe extern "C" fn(Ptr, c_int, Ptr, Ptr, Async, Ptr),
    g_volume_mount_finish: unsafe extern "C" fn(Ptr, Ptr, *mut *mut GError) -> c_int,
    g_file_new_for_uri: unsafe extern "C" fn(*const c_char) -> Ptr,
    g_file_get_uri: unsafe extern "C" fn(Ptr) -> *mut c_char,
    g_file_get_path: unsafe extern "C" fn(Ptr) -> *mut c_char,
    g_file_mount_enclosing_volume: unsafe extern "C" fn(Ptr, c_int, Ptr, Ptr, Async, Ptr),
    g_file_mount_enclosing_volume_finish: unsafe extern "C" fn(Ptr, Ptr, *mut *mut GError) -> c_int,
    g_mount_operation_new: unsafe extern "C" fn() -> Ptr,
    g_mount_operation_set_username: unsafe extern "C" fn(Ptr, *const c_char),
    g_mount_operation_set_domain: unsafe extern "C" fn(Ptr, *const c_char),
    g_mount_operation_set_password: unsafe extern "C" fn(Ptr, *const c_char),
    g_mount_operation_set_anonymous: unsafe extern "C" fn(Ptr, c_int),
    g_mount_operation_set_password_save: unsafe extern "C" fn(Ptr, c_int),
    g_mount_operation_reply: unsafe extern "C" fn(Ptr, c_int),
    g_signal_connect_data: unsafe extern "C" fn(Ptr, *const c_char, Option<unsafe extern "C" fn()>, Ptr, Option<unsafe extern "C" fn(Ptr, Ptr)>, c_int) -> libc::c_ulong,
    g_signal_handlers_disconnect_matched: unsafe extern "C" fn(Ptr, u32, u32, u32, Ptr, Ptr, Ptr) -> u32,
    g_main_context_new: unsafe extern "C" fn() -> Ptr,
    g_main_context_unref: unsafe extern "C" fn(Ptr),
    g_main_context_push_thread_default: unsafe extern "C" fn(Ptr),
    g_main_context_pop_thread_default: unsafe extern "C" fn(Ptr),
    g_main_context_invoke: unsafe extern "C" fn(Ptr, unsafe extern "C" fn(Ptr) -> c_int, Ptr),
    g_main_loop_new: unsafe extern "C" fn(Ptr, c_int) -> Ptr,
    g_main_loop_run: unsafe extern "C" fn(Ptr),
    g_main_loop_quit: unsafe extern "C" fn(Ptr),
    g_main_loop_unref: unsafe extern "C" fn(Ptr),
}
impl Api {
    pub fn reply_failure(
        &self,
        message: &crate::dbus::Message,
    ) -> (Failure, Option<unmount_receipt::NativeError>) {
        let name = CString::new(
            message
                .error_name
                .as_deref()
                .unwrap_or("org.freedesktop.DBus.Error.Failed"),
        )
        .unwrap();
        // Backend text is transient input for GLib's exact native error mapping;
        // it is never copied into logs, snapshots or user-facing messages.
        let detail = CString::new(match message.body.as_slice() {
            [crate::dbus::Value::Str(s)] => s.as_str(),
            _ => "",
        })
        .unwrap();
        // SAFETY: public GLib ABI copies both live NUL-terminated inputs and
        // returns one owned GError; capture facts before failure() frees it.
        let error =
            unsafe { (self.g_dbus_error_new_for_dbus_error)(name.as_ptr(), detail.as_ptr()) };
        let native = self.unmount_error(error);
        (self.failure(error), native)
    }
    pub fn check_reply(&self, message: &crate::dbus::Message) -> Result<(), Failure> {
        if message.kind == crate::dbus::MessageKind::Error {
            Err(self.reply_failure(message).0)
        } else {
            Ok(())
        }
    }
    pub fn unmount_error(&self, error: *const GError) -> Option<unmount_receipt::NativeError> {
        use unmount_receipt::{Domain, NativeError};
        if error.is_null() {
            return None;
        }
        // SAFETY: the native completion owns this live GError until failure()
        // frees it; the public GLib calls only look up existing static quarks.
        let (quark, code) = unsafe { ((*error).domain, (*error).code) };
        let domain = [
            (c"g-io-error-quark", Domain::Gio),
            (c"g-dbus-error-quark", Domain::Dbus),
            (c"g-tls-error-quark", Domain::Tls),
            (c"g-file-error-quark", Domain::File),
            (c"g-exec-error-quark", Domain::Spawn),
            (c"g-vfs-error-quark", Domain::Gvfs),
        ]
        .into_iter()
        .find_map(|(name, domain)| {
            // SAFETY: every name is a static NUL-terminated native domain name.
            let known = unsafe { (self.g_quark_try_string)(name.as_ptr()) };
            (known != 0 && known == quark).then_some(domain)
        })
        .unwrap_or(Domain::Other);
        Some(NativeError {
            domain,
            quark,
            code,
        })
    }
    pub fn owned(self: &Arc<Self>, p: Ptr) -> Option<Obj> {
        (!p.is_null()).then(|| Obj {
            p: p as usize,
            api: Arc::clone(self),
        })
    }
    pub fn string(&self, p: *mut c_char) -> Option<String> {
        if p.is_null() {
            return None;
        }
        let s = text(p);
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.g_free)(p.cast());
        }
        Some(s)
    }
    pub fn failure(&self, p: *mut GError) -> Failure {
        if p.is_null() {
            return Failure::new(FailureKind::Io, "The device did not finish the operation.");
        }
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        let (code, message) = unsafe { ((*p).code, text((*p).message)) };
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        let domain = unsafe { (*p).domain };
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        let domain_name = text(unsafe { (self.g_quark_to_string)(domain) });
        let kind = if domain_name == "g-tls-error-quark" && code == 2 {
            FailureKind::TlsCertificate
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        } else if domain == unsafe { (self.g_io_error_quark)() } {
            match code {
                14 => FailureKind::Permission,
                15 => FailureKind::Unsupported,
                16 => FailureKind::Disconnected,
                19 => FailureKind::Cancelled,
                26 | 20 => FailureKind::Busy,
                _ => {
                    if message.to_lowercase().contains("busy") {
                        FailureKind::Busy
                    } else if message.contains("MTP") || message.to_lowercase().contains("locked") {
                        FailureKind::LockedOrNotOffering
                    } else {
                        FailureKind::Io
                    }
                }
            }
        } else {
            FailureKind::Io
        };
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.g_error_free)(p);
        }
        let message = match kind {
            FailureKind::TlsCertificate => "The server certificate was rejected. Fix the server certificate before reconnecting.",
            FailureKind::Permission => "Access to the source or local destination was denied. Check access before trying again.",
            FailureKind::Busy => "Another program is using this device. Close it and reconnect.",
            FailureKind::Unsupported => "This device does not support that operation.",
            FailureKind::Disconnected => "The device is no longer connected.",
            FailureKind::Cancelled => "The operation was cancelled; partial local output was kept.",
            FailureKind::LockedOrNotOffering => {
                "Unlock the device and choose its file-transfer or camera mode."
            }
            _ => "The device could not finish the operation. Reconnect it and try again.",
        };
        let mut failure = Failure::new(kind, message);
        failure.native = Some(NativeFailure {
            domain: domain_name,
            code,
        });
        failure
    }
}

#[cfg(test)]
pub(in crate::gvfs) fn unmount_error_for_test(
    unknown: bool,
    code: i32,
    message: &str,
) -> (Failure, unmount_receipt::NativeError) {
    let api = Api::load().unwrap();
    type Intern = unsafe extern "C" fn(*const c_char) -> u32;
    type Make = unsafe extern "C" fn(u32, c_int, *const c_char) -> *mut GError;
    // SAFETY: these required GLib symbols have their exact public ABI. The Api
    // library stays loaded through allocation, fact capture and native freeing.
    let (intern, make): (Intern, Make) = unsafe {
        let intern = libc::dlsym(api._library as Ptr, c"g_quark_from_string".as_ptr());
        let make = libc::dlsym(api._library as Ptr, c"g_error_new_literal".as_ptr());
        assert!(!intern.is_null() && !make.is_null());
        (
            std::mem::transmute::<Ptr, Intern>(intern),
            std::mem::transmute::<Ptr, Make>(make),
        )
    };
    let message = CString::new(message).unwrap();
    // SAFETY: native allocation copies the message; this test keeps the live
    // GError through fact capture and gives failure() its one ownership share.
    let error = unsafe {
        let domain = if unknown {
            intern(c"SECRET-unknown-domain".as_ptr())
        } else {
            (api.g_io_error_quark)()
        };
        make(domain, code, message.as_ptr())
    };
    let fact = api.unmount_error(error).unwrap();
    (api.failure(error), fact)
}
pub(in crate::gvfs) fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe { CStr::from_ptr(p) }
            .to_string_lossy()
            .chars()
            .take(1024)
            .collect()
    }
}
pub(in crate::gvfs) struct Obj {
    p: usize,
    pub api: Arc<Api>,
}
impl Obj {
    pub fn ptr(&self) -> Ptr {
        self.p as Ptr
    }
}
impl Clone for Obj {
    fn clone(&self) -> Self {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.api.g_object_ref)(self.ptr());
        }
        Self {
            p: self.p,
            api: Arc::clone(&self.api),
        }
    }
}
impl Drop for Obj {
    fn drop(&mut self) {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.api.g_object_unref)(self.ptr());
        }
    }
}
pub(in crate::gvfs) struct Context {
    pub api: Arc<Api>,
    pub context: usize,
    pub loop_: usize,
}
impl Context {
    pub fn new(api: &Arc<Api>) -> Self {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            let context = (api.g_main_context_new)();
            (api.g_main_context_push_thread_default)(context);
            let loop_ = (api.g_main_loop_new)(context, 0);
            Self {
                api: Arc::clone(api),
                context: context as usize,
                loop_: loop_ as usize,
            }
        }
    }
    pub fn run(&self) {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.api.g_main_loop_run)(self.loop_ as Ptr);
        }
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: All GIO pointers here are owned or borrowed from live GLib objects. The function table retains its library for this helper process; each field matches the public native ABI.
        unsafe {
            (self.api.g_main_context_pop_thread_default)(self.context as Ptr);
            (self.api.g_main_loop_unref)(self.loop_ as Ptr);
            (self.api.g_main_context_unref)(self.context as Ptr);
        }
    }
}
