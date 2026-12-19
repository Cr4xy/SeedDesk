//! Bounded fixture exchange inside an interactive guest, together with the
//! shared `probe_support` Wayland helpers and delegation macros used by the
//! `smithay-client-toolkit` VM probes (including `shutdown_probe.rs`).
//!
//! The controller transports bytes only to this helper's stdin or from its
//! stdout. Every path is resolved component by component beneath a dedicated
//! runtime directory with `O_NOFOLLOW`, so neither `..` nor a guest-created
//! symlink can turn a fixture operation into access to another guest path.

use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{bail, ensure, Context, Result};

const MAX_BYTES: usize = 24 * 1024;
const MAX_PATH_BYTES: usize = 240;
const MAX_COMPONENT_BYTES: usize = 64;
const MAX_COMPONENTS: usize = 16;
static TEMPORARY_NONCE: AtomicU64 = AtomicU64::new(1);

fn fixture_root() -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/run/user/{uid}/seeddesk-vm-fixtures"))
}

fn validate_path(path: &str) -> Result<Vec<&str>> {
    ensure!(
        !path.is_empty() && path.len() <= MAX_PATH_BYTES,
        "fixture path must be between 1 and {MAX_PATH_BYTES} UTF-8 bytes"
    );
    ensure!(!path.starts_with('/'), "fixture path must be relative");
    let components = path.split('/').collect::<Vec<_>>();
    ensure!(
        components.len() <= MAX_COMPONENTS,
        "fixture path has too many components"
    );
    for component in &components {
        ensure!(
            !component.is_empty() && *component != "." && *component != "..",
            "fixture path contains an empty, dot, or traversal component"
        );
        ensure!(
            component.len() <= MAX_COMPONENT_BYTES,
            "fixture path component is too long"
        );
        ensure!(
            !component.chars().any(char::is_control),
            "fixture path contains a control character"
        );
    }
    Ok(components)
}

fn c_string(value: &str) -> Result<CString> {
    CString::new(value).context("fixture path component contains a NUL byte")
}

fn owned_fd(raw: libc::c_int, what: &str) -> Result<OwnedFd> {
    if raw < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| what.to_owned());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn open_root(root: &Path) -> Result<OwnedFd> {
    let root = CString::new(root.as_os_str().as_encoded_bytes())
        .context("guest fixture root contains a NUL byte")?;
    let made = unsafe { libc::mkdir(root.as_ptr(), 0o700) };
    if made != 0 {
        let error = std::io::Error::last_os_error();
        ensure!(
            error.kind() == std::io::ErrorKind::AlreadyExists,
            "create the guest fixture area: {error}"
        );
    }
    let root = owned_fd(
        unsafe {
            libc::open(
                root.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        },
        "open the guest fixture area without following a symlink",
    )?;
    let restricted = unsafe { libc::fchmod(root.as_raw_fd(), 0o700) };
    ensure!(
        restricted == 0,
        "restrict the guest fixture area: {}",
        std::io::Error::last_os_error()
    );
    Ok(root)
}

fn open_parent(root: &Path, path: &str, create: bool) -> Result<(OwnedFd, CString)> {
    let components = validate_path(path)?;
    let (leaf, parents) = components
        .split_last()
        .context("fixture path has no final component")?;
    let mut directory = open_root(root)?;
    for component in parents {
        let component = c_string(component)?;
        if create {
            let made = unsafe { libc::mkdirat(directory.as_raw_fd(), component.as_ptr(), 0o700) };
            if made != 0 {
                let error = std::io::Error::last_os_error();
                ensure!(
                    error.kind() == std::io::ErrorKind::AlreadyExists,
                    "create a guest fixture directory: {error}"
                );
            }
        }
        directory = owned_fd(
            unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    component.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            },
            "open a guest fixture directory without following a symlink",
        )?;
    }
    Ok((directory, c_string(leaf)?))
}

fn write_fixture_at(root: &Path, path: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= MAX_BYTES,
        "fixture payload exceeds {MAX_BYTES} bytes"
    );
    let (directory, leaf) = open_parent(root, path, true)?;
    let nonce = TEMPORARY_NONCE.fetch_add(1, Ordering::Relaxed);
    let temporary = c_string(&format!(".seeddesk-upload-{}-{nonce}", std::process::id()))?;
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    let mut file = owned_fd(raw, "create a temporary guest fixture").map(File::from)?;
    let written = file.write_all(bytes);
    drop(file);
    if let Err(error) = written {
        unsafe {
            libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0);
        }
        return Err(error).context("write a guest fixture");
    }
    let renamed = unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            temporary.as_ptr(),
            directory.as_raw_fd(),
            leaf.as_ptr(),
        )
    };
    if renamed != 0 {
        let error = std::io::Error::last_os_error();
        unsafe {
            libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0);
        }
        return Err(error).context("install the guest fixture atomically");
    }
    Ok(())
}

fn read_fixture_at(root: &Path, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(
        (1..=MAX_BYTES + 1).contains(&max_bytes),
        "fixture read limit is outside the bounded exchange"
    );
    let (directory, leaf) = open_parent(root, path, false)?;
    let raw = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    let fd = owned_fd(raw, "open a guest fixture without following a symlink")?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let status = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
    ensure!(
        status == 0,
        "inspect the guest fixture: {}",
        std::io::Error::last_os_error()
    );
    let stat = unsafe { stat.assume_init() };
    ensure!(
        stat.st_mode & libc::S_IFMT == libc::S_IFREG,
        "the guest fixture is not a regular file"
    );
    let mut bytes = Vec::with_capacity(max_bytes.min(MAX_BYTES));
    File::from(fd)
        .take(u64::try_from(max_bytes)?)
        .read_to_end(&mut bytes)
        .context("read the guest fixture")?;
    Ok(bytes)
}

pub fn run() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        Some("--fixture-upload") => {
            let path = arguments
                .next()
                .context("--fixture-upload needs a relative path")?;
            ensure!(
                arguments.next().is_none(),
                "unexpected fixture-upload argument"
            );
            let mut bytes = Vec::new();
            std::io::stdin()
                .take(u64::try_from(MAX_BYTES + 1)?)
                .read_to_end(&mut bytes)
                .context("read the bounded fixture payload")?;
            ensure!(
                bytes.len() <= MAX_BYTES,
                "fixture payload exceeds {MAX_BYTES} bytes"
            );
            write_fixture_at(&fixture_root(), &path, &bytes)
        }
        Some("--fixture-download") => {
            let path = arguments
                .next()
                .context("--fixture-download needs a relative path")?;
            let max_bytes = arguments
                .next()
                .context("--fixture-download needs a byte limit")?
                .parse::<usize>()
                .context("fixture byte limit is not a number")?;
            ensure!(
                arguments.next().is_none(),
                "unexpected fixture-download argument"
            );
            let bytes = read_fixture_at(&fixture_root(), &path, max_bytes)?;
            std::io::stdout()
                .write_all(&bytes)
                .context("return the bounded guest fixture")
        }
        _ => bail!("fixture helper needs --fixture-upload or --fixture-download"),
    }
}

pub fn read_fixture(path: &str, max_bytes: usize) -> Result<Vec<u8>> {
    read_fixture_at(&fixture_root(), path, max_bytes)
}

#[allow(dead_code)]
pub(crate) mod probe_support {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use anyhow::{Context, Result};
    use smithay_client_toolkit::{
        compositor::{CompositorState, SurfaceData},
        globals::GlobalData,
        reexports::{
            calloop::EventLoop,
            calloop_wayland_source::WaylandSource,
            protocols::xdg::{
                decoration::zv1::client::{
                    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
                    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
                },
                dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1,
                shell::client::{
                    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
                },
            },
        },
        seat::{
            keyboard::{KeyEvent, Modifiers},
            Capability,
        },
        shell::{
            xdg::{
                window::{Window, WindowConfigure, WindowData, WindowDecorations, WindowHandler},
                XdgShell,
            },
            WaylandSurface,
        },
        shm::{slot::SlotPool, Shm, ShmHandler},
    };
    use wayland_client::{
        globals::{registry_queue_init, GlobalList, GlobalListContents},
        protocol::{
            wl_compositor::WlCompositor, wl_registry::WlRegistry, wl_seat::WlSeat, wl_shm,
            wl_surface,
        },
        Connection, Dispatch, QueueHandle,
    };

    pub(crate) struct WaylandLoop<T: 'static> {
        pub connection: Connection,
        pub globals: GlobalList,
        pub queue: QueueHandle<T>,
        pub event_loop: EventLoop<'static, T>,
    }

    impl<T: 'static> WaylandLoop<T> {
        pub(crate) fn connect(label: &str) -> Result<Self>
        where
            T: Dispatch<WlRegistry, GlobalListContents>,
        {
            let connection = Connection::connect_to_env()
                .with_context(|| format!("connect {label} to SeedDesk"))?;
            let (globals, event_queue) = registry_queue_init(&connection)
                .with_context(|| format!("enumerate {label} Wayland globals"))?;
            let queue = event_queue.handle();
            let event_loop: EventLoop<T> =
                EventLoop::try_new().with_context(|| format!("create {label} loop"))?;
            WaylandSource::new(connection.clone(), event_queue)
                .insert(event_loop.handle())
                .map_err(|error| error.error)
                .with_context(|| format!("insert {label} Wayland source"))?;
            Ok(Self {
                connection,
                globals,
                queue,
                event_loop,
            })
        }
    }

    pub(crate) fn bind_compositor_shell_shm<T>(
        globals: &GlobalList,
        queue: &QueueHandle<T>,
        label: &str,
    ) -> Result<(CompositorState, XdgShell, Shm)>
    where
        T: ShmHandler
            + Dispatch<WlCompositor, GlobalData>
            + Dispatch<XdgWmBase, GlobalData>
            + Dispatch<XdgWmDialogV1, GlobalData>
            + Dispatch<ZxdgDecorationManagerV1, GlobalData>
            + Dispatch<wl_shm::WlShm, GlobalData>
            + 'static,
    {
        let compositor = CompositorState::bind(globals, queue)
            .with_context(|| format!("SeedDesk omitted wl_compositor for {label}"))?;
        let shell = XdgShell::bind(globals, queue)
            .with_context(|| format!("SeedDesk omitted xdg-shell for {label}"))?;
        let shm = Shm::bind(globals, queue)
            .with_context(|| format!("SeedDesk omitted wl_shm for {label}"))?;
        Ok((compositor, shell, shm))
    }

    pub(crate) fn create_probe_window<T>(
        compositor: &CompositorState,
        shell: &XdgShell,
        queue: &QueueHandle<T>,
        decorations: WindowDecorations,
        title: &str,
        app_id: Option<&str>,
        min_size: (i32, i32),
    ) -> Window
    where
        T: WindowHandler
            + Dispatch<wl_surface::WlSurface, SurfaceData<()>>
            + Dispatch<XdgSurface, WindowData>
            + Dispatch<XdgToplevel, WindowData>
            + Dispatch<ZxdgToplevelDecorationV1, WindowData>
            + 'static,
    {
        let surface = compositor.create_surface(queue);
        let window = shell.create_window(surface, decorations, queue);
        window.set_title(title);
        if let Some(app_id) = app_id {
            window.set_app_id(app_id);
        }
        window.set_min_size(Some((min_size.0 as u32, min_size.1 as u32)));
        window.commit();
        window
    }

    pub(crate) fn write_marker(
        directory: &Path,
        name: &str,
        contents: impl AsRef<[u8]>,
        label: &str,
    ) -> Result<()> {
        seeddesk_atomic_file::write(directory.join(name), contents)
            .with_context(|| format!("write {label} marker {name}"))
    }

    pub(crate) fn ensure_state_directory(directory: &Path, label: &str) -> Result<()> {
        fs::create_dir_all(directory)
            .with_context(|| format!("create {label} state directory {}", directory.display()))
    }

    pub(crate) fn configured_size(
        configure: &WindowConfigure,
        default_width: i32,
        default_height: i32,
    ) -> (i32, i32) {
        (
            configure.new_size.0.map_or(default_width, |w| {
                i32::try_from(w.get()).unwrap_or(default_width)
            }),
            configure.new_size.1.map_or(default_height, |h| {
                i32::try_from(h.get()).unwrap_or(default_height)
            }),
        )
    }

    pub(crate) const fn rgba_to_bgra([red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
        [blue, green, red, alpha]
    }

    pub(crate) fn attach_solid_shm(
        pool: &mut SlotPool,
        surface: &wl_surface::WlSurface,
        (width, height): (i32, i32),
        scale: Option<i32>,
        bgra: [u8; 4],
        label: &str,
    ) -> Result<()> {
        let (width, height) = match scale {
            Some(factor) => (
                width.max(1).saturating_mul(factor),
                height.max(1).saturating_mul(factor),
            ),
            None => (width, height),
        };
        let stride = width
            .checked_mul(4)
            .with_context(|| format!("{label} buffer stride overflow"))?;
        let bytes = usize::try_from(
            stride
                .checked_mul(height)
                .with_context(|| format!("{label} buffer size overflow"))?,
        )
        .with_context(|| format!("{label} buffer has a negative size"))?;
        let (buffer, canvas) = pool
            .create_buffer(width, height, stride, wl_shm::Format::Argb8888)
            .with_context(|| format!("allocate {label} buffer"))?;
        for pixel in canvas[..bytes].as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&bgra);
        }
        if let Some(factor) = scale {
            surface.set_buffer_scale(factor);
        }
        surface.damage_buffer(0, 0, width, height);
        buffer
            .attach_to(surface)
            .with_context(|| format!("attach {label} buffer"))?;
        Ok(())
    }

    pub(crate) fn draw_solid_window(
        pool: &mut SlotPool,
        window: &Window,
        size: (i32, i32),
        scale: Option<i32>,
        bgra: [u8; 4],
        label: &str,
    ) -> Result<()> {
        attach_solid_shm(pool, window.wl_surface(), size, scale, bgra, label)?;
        window.commit();
        Ok(())
    }

    pub(crate) fn session_bus_socket(label: &str) -> Result<PathBuf> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .with_context(|| format!("{label} has no private session bus"))?;
        let path = address
            .split(';')
            .find_map(|part| part.strip_prefix("unix:path="))
            .and_then(|part| part.split(',').next())
            .filter(|path| !path.is_empty())
            .with_context(|| format!("{label}'s private bus has no filesystem socket"))?;
        Ok(PathBuf::from(path))
    }

    pub(crate) fn bounded_utf8(text: &str, max_bytes: usize) -> &str {
        let mut end = text.len().min(max_bytes);
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    }

    pub(crate) trait ProbeCompositor: Sized {
        fn on_scale_factor(&mut self, _surface: &wl_surface::WlSurface, _factor: i32) {}
        fn on_frame(&mut self) {}
        fn on_surface_enter(&mut self, _surface: &wl_surface::WlSurface) {}
        fn on_surface_leave(&mut self, _surface: &wl_surface::WlSurface) {}
    }

    pub(crate) trait ProbeSeat: Sized {
        fn on_new_capability(
            &mut self,
            queue: &QueueHandle<Self>,
            seat: WlSeat,
            capability: Capability,
        );
        fn on_remove_capability(&mut self, capability: Capability);
        fn on_remove_seat(&mut self) {}
    }

    pub(crate) trait ProbeKeyboard: Sized {
        fn on_key_enter(
            &mut self,
            _connection: &Connection,
            _surface: &wl_surface::WlSurface,
            _keys: &[u32],
        ) {
        }
        fn on_key_leave(&mut self, _surface: &wl_surface::WlSurface) {}
        fn on_press_key(
            &mut self,
            _connection: &Connection,
            _queue: &QueueHandle<Self>,
            _serial: u32,
            _event: KeyEvent,
        ) {
        }
        fn on_release_key(&mut self, _event: KeyEvent) {}
        fn on_modifiers(&mut self, _modifiers: Modifiers) {}
    }
}

#[allow(unused_macros)]
macro_rules! impl_probe_registry {
    ($ty:ty; shm; $($handler:ty),+ $(,)?) => {
        impl ::smithay_client_toolkit::shm::ShmHandler for $ty {
            fn shm_state(&mut self) -> &mut ::smithay_client_toolkit::shm::Shm { &mut self.shm }
        }
        crate::fixture_probe::impl_probe_registry!($ty; $($handler),+);
    };
    ($ty:ty; $($handler:ty),+ $(,)?) => {
        impl ::smithay_client_toolkit::output::OutputHandler for $ty {
            fn output_state(&mut self) -> &mut ::smithay_client_toolkit::output::OutputState {
                &mut self.output_state
            }
            fn new_output(&mut self, _: &::wayland_client::Connection, _: &::wayland_client::QueueHandle<Self>, _: ::wayland_client::protocol::wl_output::WlOutput) {}
            fn update_output(&mut self, _: &::wayland_client::Connection, _: &::wayland_client::QueueHandle<Self>, _: ::wayland_client::protocol::wl_output::WlOutput) {}
            fn output_destroyed(&mut self, _: &::wayland_client::Connection, _: &::wayland_client::QueueHandle<Self>, _: ::wayland_client::protocol::wl_output::WlOutput) {}
        }
        impl ::smithay_client_toolkit::registry::ProvidesRegistryState for $ty {
            fn registry(&mut self) -> &mut ::smithay_client_toolkit::registry::RegistryState {
                &mut self.registry_state
            }
            ::smithay_client_toolkit::registry_handlers![$($handler),+];
        }
        ::smithay_client_toolkit::delegate_dispatch2!($ty);
        ::smithay_client_toolkit::delegate_registry!($ty);
    };
}
#[allow(unused_imports)]
pub(crate) use impl_probe_registry;

#[allow(unused_macros)]
macro_rules! impl_noop_compositor_handler {
    ($ty:ty) => {
        impl crate::fixture_probe::probe_support::ProbeCompositor for $ty {}
        crate::fixture_probe::impl_compositor_handler!($ty);
    };
}
#[allow(unused_imports)]
pub(crate) use impl_noop_compositor_handler;

#[allow(unused_macros)]
macro_rules! impl_compositor_handler {
    ($ty:ty) => {
        impl ::smithay_client_toolkit::compositor::CompositorHandler for $ty {
            fn scale_factor_changed(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                surface: &::wayland_client::protocol::wl_surface::WlSurface,
                factor: i32,
            ) {
                crate::fixture_probe::probe_support::ProbeCompositor::on_scale_factor(
                    self, surface, factor,
                );
            }
            fn transform_changed(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_surface::WlSurface,
                _: ::wayland_client::protocol::wl_output::Transform,
            ) {
            }
            fn frame(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_surface::WlSurface,
                _: u32,
            ) {
                crate::fixture_probe::probe_support::ProbeCompositor::on_frame(self);
            }
            fn surface_enter(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                surface: &::wayland_client::protocol::wl_surface::WlSurface,
                _: &::wayland_client::protocol::wl_output::WlOutput,
            ) {
                crate::fixture_probe::probe_support::ProbeCompositor::on_surface_enter(
                    self, surface,
                );
            }
            fn surface_leave(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                surface: &::wayland_client::protocol::wl_surface::WlSurface,
                _: &::wayland_client::protocol::wl_output::WlOutput,
            ) {
                crate::fixture_probe::probe_support::ProbeCompositor::on_surface_leave(
                    self, surface,
                );
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use impl_compositor_handler;

#[allow(unused_macros)]
macro_rules! impl_seat_handler {
    ($ty:ty) => {
        impl ::smithay_client_toolkit::seat::SeatHandler for $ty {
            fn seat_state(&mut self) -> &mut ::smithay_client_toolkit::seat::SeatState {
                &mut self.seat_state
            }
            fn new_seat(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: ::wayland_client::protocol::wl_seat::WlSeat,
            ) {
            }
            fn new_capability(
                &mut self,
                _: &::wayland_client::Connection,
                queue: &::wayland_client::QueueHandle<Self>,
                seat: ::wayland_client::protocol::wl_seat::WlSeat,
                capability: ::smithay_client_toolkit::seat::Capability,
            ) {
                crate::fixture_probe::probe_support::ProbeSeat::on_new_capability(
                    self, queue, seat, capability,
                );
            }
            fn remove_capability(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: ::wayland_client::protocol::wl_seat::WlSeat,
                capability: ::smithay_client_toolkit::seat::Capability,
            ) {
                crate::fixture_probe::probe_support::ProbeSeat::on_remove_capability(
                    self, capability,
                );
            }
            fn remove_seat(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: ::wayland_client::protocol::wl_seat::WlSeat,
            ) {
                crate::fixture_probe::probe_support::ProbeSeat::on_remove_seat(self);
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use impl_seat_handler;

#[allow(unused_macros)]
macro_rules! impl_keyboard_handler {
    ($ty:ty) => {
        impl ::smithay_client_toolkit::seat::keyboard::KeyboardHandler for $ty {
            fn repeat_key(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                _: u32,
                _: ::smithay_client_toolkit::seat::keyboard::KeyEvent,
            ) {
            }
            fn enter(
                &mut self,
                connection: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                surface: &::wayland_client::protocol::wl_surface::WlSurface,
                _: u32,
                keys: &[u32],
                _: &[::smithay_client_toolkit::seat::keyboard::Keysym],
            ) {
                crate::fixture_probe::probe_support::ProbeKeyboard::on_key_enter(
                    self, connection, surface, keys,
                );
            }
            fn leave(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                surface: &::wayland_client::protocol::wl_surface::WlSurface,
                _: u32,
            ) {
                crate::fixture_probe::probe_support::ProbeKeyboard::on_key_leave(self, surface);
            }
            fn press_key(
                &mut self,
                connection: &::wayland_client::Connection,
                queue: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                serial: u32,
                event: ::smithay_client_toolkit::seat::keyboard::KeyEvent,
            ) {
                crate::fixture_probe::probe_support::ProbeKeyboard::on_press_key(
                    self, connection, queue, serial, event,
                );
            }
            fn release_key(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                _: u32,
                event: ::smithay_client_toolkit::seat::keyboard::KeyEvent,
            ) {
                crate::fixture_probe::probe_support::ProbeKeyboard::on_release_key(self, event);
            }
            fn update_modifiers(
                &mut self,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
                _: &::wayland_client::protocol::wl_keyboard::WlKeyboard,
                _: u32,
                modifiers: ::smithay_client_toolkit::seat::keyboard::Modifiers,
                _: ::smithay_client_toolkit::seat::keyboard::RawModifiers,
                _: u32,
            ) {
                crate::fixture_probe::probe_support::ProbeKeyboard::on_modifiers(self, modifiers);
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use impl_keyboard_handler;

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };

    use super::*;

    #[test]
    fn text_and_binary_fixtures_round_trip_in_nested_directories() {
        let root = tempfile::tempdir().unwrap();
        write_fixture_at(root.path(), "text/readme.txt", "Grüße".as_bytes()).unwrap();
        assert_eq!(
            read_fixture_at(root.path(), "text/readme.txt", MAX_BYTES).unwrap(),
            "Grüße".as_bytes()
        );
        let binary = b"\0\xff\x80fixture";
        write_fixture_at(root.path(), "binary/blob.bin", binary).unwrap();
        assert_eq!(
            read_fixture_at(root.path(), "binary/blob.bin", MAX_BYTES).unwrap(),
            binary
        );
    }

    #[test]
    fn traversal_empty_components_and_oversized_payloads_are_refused() {
        let root = tempfile::tempdir().unwrap();
        for path in [
            "",
            "/absolute",
            "../outside",
            "a/../outside",
            "a//b",
            "a/./b",
        ] {
            assert!(
                write_fixture_at(root.path(), path, b"no").is_err(),
                "{path:?}"
            );
        }
        assert!(write_fixture_at(root.path(), "large", &vec![0; MAX_BYTES + 1]).is_err());
        write_fixture_at(root.path(), "bounded", &vec![0; MAX_BYTES]).unwrap();
        assert_eq!(
            read_fixture_at(root.path(), "bounded", MAX_BYTES + 1)
                .unwrap()
                .len(),
            MAX_BYTES
        );
    }

    #[test]
    fn a_symlink_cannot_escape_the_fixture_area() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(outside.path().join("evidence"), b"untouched").unwrap();
        symlink(outside.path(), root.path().join("escape")).unwrap();

        assert!(write_fixture_at(root.path(), "escape/created", b"bad").is_err());
        assert!(read_fixture_at(root.path(), "escape/evidence", MAX_BYTES).is_err());
        assert_eq!(
            fs::read(outside.path().join("evidence")).unwrap(),
            b"untouched"
        );
        assert!(!outside.path().join("created").exists());
    }

    #[test]
    fn a_symlink_in_place_of_the_fixture_root_is_not_followed_or_modified() {
        let parent = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::set_permissions(outside.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let root = parent.path().join("fixtures");
        symlink(outside.path(), &root).unwrap();

        assert!(write_fixture_at(&root, "created", b"bad").is_err());
        assert!(!outside.path().join("created").exists());
        assert_eq!(
            fs::metadata(outside.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn downloads_are_regular_files_and_report_the_callers_extra_byte() {
        let root = tempfile::tempdir().unwrap();
        write_fixture_at(root.path(), "eleven", b"hello world").unwrap();
        assert_eq!(
            read_fixture_at(root.path(), "eleven", 6).unwrap(),
            b"hello "
        );
        fs::create_dir(root.path().join("directory")).unwrap();
        assert!(read_fixture_at(root.path(), "directory", 8).is_err());
        symlink(root.path().join("eleven"), root.path().join("link")).unwrap();
        assert!(read_fixture_at(root.path(), "link", 8).is_err());
    }
}
