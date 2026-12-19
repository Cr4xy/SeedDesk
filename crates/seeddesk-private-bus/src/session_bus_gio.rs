//! Filename-aware launches through the distribution's public GLib/GIO ABI.
//!
//! GIO expands Exec and owns Terminal/Path handling. Loading the selected
//! filename preserves `%k` and avoids another association or content-type query.
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::OnceLock,
};

use libc::{c_char, c_int, c_void};

type Ptr = *mut c_void;

#[repr(C)]
struct GList {
    data: Ptr,
    next: *mut GList,
    prev: *mut GList,
}

macro_rules! api {
    ($($name:ident: $ty:ty),* $(,)?) => {
        struct Api { $($name: $ty),* }
        impl Api {
            fn load() -> Result<Self, String> {
                // SAFETY: a static NUL-terminated soname and standard flags.
                // Like the GVfs native helper, retain GLib for this process's
                // lifetime: its worker threads may outlive a launch call.
                let library = unsafe {
                    libc::dlopen(c"libgio-2.0.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
                };
                if library.is_null() {
                    return Err("The GLib/GIO system libraries are unavailable.".into());
                }
                Ok(Self {
                    // SAFETY: each declared type matches its public GIO ABI;
                    // the library stays loaded as long as these pointers live.
                    $($name: unsafe { symbol(library, concat!(stringify!($name), "\0").as_bytes())? }),*
                })
            }
        }
    }
}

unsafe fn symbol<F: Copy>(library: Ptr, name: &[u8]) -> Result<F, String> {
    let name = CStr::from_bytes_with_nul(name).expect("a static symbol name");
    // SAFETY: the caller keeps the library loaded; name is NUL-terminated.
    let pointer = unsafe { libc::dlsym(library, name.as_ptr()) };
    if pointer.is_null() {
        return Err(format!(
            "The installed GLib/GIO libraries lack {}.",
            name.to_string_lossy()
        ));
    }
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<Ptr>());
    // SAFETY: the caller supplies the exact public ABI for this symbol.
    Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

api! {
    g_desktop_app_info_new_from_filename: unsafe extern "C" fn(*const c_char) -> Ptr,
    g_file_new_for_path: unsafe extern "C" fn(*const c_char) -> Ptr,
    g_app_launch_context_new: unsafe extern "C" fn() -> Ptr,
    g_app_launch_context_setenv: unsafe extern "C" fn(Ptr, *const c_char, *const c_char),
    g_app_launch_context_unsetenv: unsafe extern "C" fn(Ptr, *const c_char),
    g_app_info_launch: unsafe extern "C" fn(Ptr, *mut GList, Ptr, *mut Ptr) -> c_int,
    g_object_unref: unsafe extern "C" fn(Ptr),
    g_error_free: unsafe extern "C" fn(Ptr),
}

struct Object<'a> {
    pointer: Ptr,
    api: &'a Api,
}

impl Drop for Object<'_> {
    fn drop(&mut self) {
        // SAFETY: this owns one reference to a non-null live GObject.
        unsafe { (self.api.g_object_unref)(self.pointer) };
    }
}

impl Api {
    fn object(&self, pointer: Ptr) -> Option<Object<'_>> {
        (!pointer.is_null()).then(|| Object { pointer, api: self })
    }
}

pub fn launch(
    entry: &Path,
    path: &Path,
    token: Option<&str>,
    startup_id: Option<&str>,
) -> io::Result<bool> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    let api = API
        .get_or_init(Api::load)
        .as_ref()
        .map_err(|message| io::Error::other(message.clone()))?;
    let filename = CString::new(entry.as_os_str().as_bytes())?;
    let path = CString::new(path.as_os_str().as_bytes())?;
    let token = token.map(CString::new).transpose()?;
    let startup_id = startup_id.map(CString::new).transpose()?;

    // SAFETY: native filename bytes are NUL-terminated and live through each
    // call. Constructors return owned GObjects, released by their guards.
    let Some(info) =
        api.object(unsafe { (api.g_desktop_app_info_new_from_filename)(filename.as_ptr()) })
    else {
        return Ok(false);
    };
    // SAFETY: this creates a local GFile, without opening or probing its type.
    let file = api
        .object(unsafe { (api.g_file_new_for_path)(path.as_ptr()) })
        .ok_or_else(|| io::Error::other("The file could not be named for its application."))?;
    // SAFETY: the constructor returns an owned GObject.
    let context = api
        .object(unsafe { (api.g_app_launch_context_new)() })
        .ok_or_else(|| io::Error::other("The application launch could not be prepared."))?;
    for (name, value) in [
        (c"XDG_ACTIVATION_TOKEN", token.as_deref()),
        (c"DESKTOP_STARTUP_ID", startup_id.as_deref()),
    ] {
        // SAFETY: the context is live, names are static and values stay live
        // until GIO has copied them. Only this context's environment changes.
        unsafe {
            match value {
                Some(value) => (api.g_app_launch_context_setenv)(
                    context.pointer,
                    name.as_ptr(),
                    value.as_ptr(),
                ),
                None => (api.g_app_launch_context_unsetenv)(context.pointer, name.as_ptr()),
            }
        }
    }
    let mut files = GList {
        data: file.pointer,
        next: std::ptr::null_mut(),
        prev: std::ptr::null_mut(),
    };
    let mut error = std::ptr::null_mut();
    // SAFETY: GIO borrows all three live objects and the single-node GList
    // for this synchronous call. The error slot starts null and receives at
    // most one owned GError. A plain context supplies no replacement startup
    // ID, so the exact activation environment above reaches the child.
    let launched =
        unsafe { (api.g_app_info_launch)(info.pointer, &mut files, context.pointer, &mut error) };
    if !error.is_null() {
        // SAFETY: GIO returned this owned GError; no other owner frees it.
        unsafe { (api.g_error_free)(error) };
    }
    Ok(launched != 0)
}
