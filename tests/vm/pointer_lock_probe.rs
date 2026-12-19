//! VM pointer-lock probe: logs pointer, relative-pointer, and lock events for cross-checking
//! against emulated input and frames, keeping the default cursor visible unless asked so a
//! stationary arrow confirms lock. Can open a second window so keyboard focus transfer tests lock
//! release.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use smithay_client_toolkit::{
    compositor::CompositorState,
    output::OutputState,
    reexports::protocols::wp::{
        cursor_shape::v1::client::{
            wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
        },
        pointer_constraints::zv1::client::{
            zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
            zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
        },
        relative_pointer::zv1::client::{
            zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
            zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
        },
    },
    registry::RegistryState,
    seat::{
        keyboard::{KeyEvent, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{wl_keyboard::WlKeyboard, wl_pointer::WlPointer, wl_seat::WlSeat, wl_surface},
    Connection, Dispatch, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const WINDOW_WIDTH: i32 = 420;
const WINDOW_HEIGHT: i32 = 300;
const COMPANION_WIDTH: i32 = 240;
const COMPANION_HEIGHT: i32 = 180;
/// wl_shm ARGB8888 is little-endian BGRA in memory. Nothing else on the desktop
/// wears either of these, so a frame can say which window is up.
const WINDOW_PIXEL: [u8; 4] = [96, 44, 154, 255];
const COMPANION_PIXEL: [u8; 4] = [44, 154, 96, 255];
/// Where the client claims to be drawing a cursor of its own while it holds the
/// pointer, in its own window's coordinates. The desktop puts the pointer here
/// when it takes the pointer back, which is the whole reason a client states it.
const CURSOR_POSITION_HINT: (f64, f64) = (40.0, 32.0);
const TIMEOUT: Duration = Duration::from_secs(180);
/// The safety net for a harness that never tells the pointer-lock probe to stop.
const POINTER_LOCK_LIFETIME: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.pointer_lock_lifetime");
const MARKER_INTERVAL: Duration = Duration::from_millis(50);

const HOLD_MARKER: &str = "hold-the-pointer";
const HINT_MARKER: &str = "hint-the-cursor";
const COMPANION_MARKER: &str = "open-another-window";
const MAPPED_MARKER: &str = "mapped";
const COMPANION_MAPPED_MARKER: &str = "companion";
const HELD_MARKER: &str = "held";
const RELEASED_MARKER: &str = "released";
const EVENT_LOG: &str = "events.log";

fn marker(directory: &Path, name: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "pointer lock probe")
}

struct PointerLockProbe {
    state_directory: PathBuf,
    events: File,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    compositor: CompositorState,
    shell: XdgShell,
    window: Window,
    companion: Option<Window>,
    companion_size: Option<(i32, i32)>,
    companion_needs_draw: bool,
    companion_mapped: bool,
    constraints: ZwpPointerConstraintsV1,
    relative_pointers: ZwpRelativePointerManagerV1,
    pointer: Option<WlPointer>,
    cursor_shapes: WpCursorShapeManagerV1,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    enter_serial: Option<u32>,
    cursor_request: String,
    keyboard: Option<WlKeyboard>,
    frames: u64,
    frame_pending: bool,
    fullscreen_asked: bool,
    /// Binds zwp_relative_pointer_v1 as soon as wl_pointer exists rather than only while locked,
    /// since the protocol requires relative motion reporting even without an active lock.
    relative: Option<ZwpRelativePointerV1>,
    lock: Option<ZwpLockedPointerV1>,
    hinted: bool,
    configured_size: Option<(i32, i32)>,
    needs_draw: bool,
    mapped: bool,
    /// Whether the pointer is standing in this window, which is what makes a
    /// constraint something the desktop could grant at all.
    entered: bool,
    exit: bool,
    failure: Option<String>,
}

impl PointerLockProbe {
    fn request_cursor(&mut self) {
        let Ok(request) = fs::read_to_string(self.state_directory.join("cursor-request")) else {
            return;
        };
        if request == self.cursor_request {
            return;
        }
        let (Some(pointer), Some(serial), Some(device)) =
            (&self.pointer, self.enter_serial, &self.cursor_device)
        else {
            return;
        };
        match request.trim() {
            "hidden" => pointer.set_cursor(serial, None, 0, 0),
            "default" => device.set_shape(serial, Shape::Default),
            _ => return,
        }
        self.cursor_request = request;
        self.record(&format!("cursor-requested {}", self.cursor_request.trim()));
    }

    fn fail(&mut self, error: impl std::fmt::Display) {
        if self.failure.is_none() {
            self.failure = Some(error.to_string());
        }
        self.exit = true;
    }

    /// Appends one observation. Flushed on every line, because the harness
    /// reads the log while this is still running.
    fn record(&mut self, line: &str) {
        if let Err(error) = writeln!(self.events, "{line}").and_then(|()| self.events.flush()) {
            self.fail(format!("record pointer lock probe event {line:?}: {error}"));
        }
    }

    fn draw(&mut self) {
        if self.needs_draw {
            if let Some((width, height)) = self.configured_size {
                let window = self.window.clone();
                if self.fill(&window, width, height, WINDOW_PIXEL) {
                    self.needs_draw = false;
                    if !self.mapped {
                        self.mapped = true;
                        let written =
                            marker(&self.state_directory, MAPPED_MARKER, "pointer-lock\n");
                        if let Err(error) = written {
                            self.fail(error);
                        }
                    }
                }
            }
        }
        if !self.companion_needs_draw {
            return;
        }
        let (Some(companion), Some((width, height))) =
            (self.companion.clone(), self.companion_size)
        else {
            return;
        };
        if self.fill(&companion, width, height, COMPANION_PIXEL) {
            self.companion_needs_draw = false;
            if !self.companion_mapped {
                self.companion_mapped = true;
                let written = marker(&self.state_directory, COMPANION_MAPPED_MARKER, "other\n");
                if let Err(error) = written {
                    self.fail(error);
                }
            }
        }
    }

    fn fill(&mut self, window: &Window, width: i32, height: i32, pixel: [u8; 4]) -> bool {
        if let Err(error) = probe_support::draw_solid_window(
            &mut self.pool,
            window,
            (width, height),
            None,
            pixel,
            "pointer lock probe",
        ) {
            self.fail(format!("{error:#}"));
            return false;
        }
        true
    }

    /// Opens an unactivated companion window with no app identity so SeedDesk refuses to auto-focus
    /// it; only user navigation moves keyboard focus there, proving user-driven pointer-lock
    /// release.
    fn open_another_window(&mut self, queue: &QueueHandle<Self>) {
        if self.companion.is_some() {
            return;
        }
        if !self.state_directory.join(COMPANION_MARKER).exists() {
            return;
        }
        let surface = self.compositor.create_surface(queue);
        let companion = self
            .shell
            .create_window(surface, WindowDecorations::None, queue);
        companion.set_title("SeedDesk pointer lock companion");
        companion.set_min_size(Some((COMPANION_WIDTH as u32, COMPANION_HEIGHT as u32)));
        companion.commit();
        self.companion = Some(companion);
        self.record("asked-for-another-window");
    }

    fn hold_the_pointer(&mut self, queue: &QueueHandle<Self>) {
        if self.lock.is_some() || !self.entered {
            return;
        }
        if !self.state_directory.join(HOLD_MARKER).exists() {
            return;
        }
        let Some(pointer) = self.pointer.clone() else {
            return;
        };
        // Locks the entire surface (region None) with Persistent lifetime so losing and regaining
        // keyboard focus does not destroy the constraint.
        let lock = self.constraints.lock_pointer(
            self.window.wl_surface(),
            &pointer,
            None,
            Lifetime::Persistent,
            queue,
            (),
        );
        self.lock = Some(lock);
        self.record("asked");
    }

    /// States where this client is drawing its own cursor while it holds the
    /// pointer. It takes effect on the next commit, exactly like everything
    /// else a surface says about itself.
    fn hint_the_cursor(&mut self) {
        if self.hinted {
            return;
        }
        if !self.state_directory.join(HINT_MARKER).exists() {
            return;
        }
        let Some(lock) = self.lock.as_ref() else {
            return;
        };
        lock.set_cursor_position_hint(CURSOR_POSITION_HINT.0, CURSOR_POSITION_HINT.1);
        self.window.wl_surface().commit();
        self.hinted = true;
        self.record(&format!(
            "hinted {} {}",
            CURSOR_POSITION_HINT.0, CURSOR_POSITION_HINT.1
        ));
    }
}

impl probe_support::ProbeCompositor for PointerLockProbe {
    fn on_frame(&mut self) {
        self.frame_pending = false;
        self.frames += 1;
        if let Err(error) = marker(&self.state_directory, "frames", self.frames.to_string()) {
            self.fail(error);
        }
    }
}

impl WindowHandler for PointerLockProbe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let companion = self
            .companion
            .as_ref()
            .is_some_and(|candidate| candidate.wl_surface() == window.wl_surface());
        if !companion {
            self.record(&format!("activated {}", configure.is_activated()));
        }
        let (default_width, default_height) = if companion {
            (COMPANION_WIDTH, COMPANION_HEIGHT)
        } else {
            (WINDOW_WIDTH, WINDOW_HEIGHT)
        };
        let size = probe_support::configured_size(&configure, default_width, default_height);
        if companion {
            self.companion_size = Some(size);
            self.companion_needs_draw = true;
        } else {
            self.configured_size = Some(size);
            self.needs_draw = true;
        }
    }
}

impl probe_support::ProbeSeat for PointerLockProbe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(queue, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(error) => self.fail(format!("bind focus probe keyboard: {error}")),
            }
        }
        if capability != Capability::Pointer || self.pointer.is_some() {
            return;
        }
        match self.seat_state.get_pointer(queue, &seat) {
            Ok(pointer) => {
                self.cursor_device = Some(self.cursor_shapes.get_pointer(&pointer, queue, ()));
                self.relative = Some(self.relative_pointers.get_relative_pointer(
                    &pointer,
                    queue,
                    (),
                ));
                self.pointer = Some(pointer);
            }
            Err(error) => self.fail(format!("bind pointer lock probe pointer: {error}")),
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Pointer {
            self.pointer = None;
            self.relative = None;
        }
    }
}

impl probe_support::ProbeKeyboard for PointerLockProbe {
    fn on_key_enter(&mut self, _: &Connection, _: &wl_surface::WlSurface, keys: &[u32]) {
        self.record(&format!("keyboard-enter {keys:?}"));
    }

    fn on_key_leave(&mut self, _: &wl_surface::WlSurface) {
        self.record("keyboard-leave");
    }

    fn on_press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: u32, key: KeyEvent) {
        self.record(&format!("key-press {}", key.raw_code));
    }

    fn on_release_key(&mut self, key: KeyEvent) {
        self.record(&format!("key-release {}", key.raw_code));
    }

    fn on_modifiers(&mut self, modifiers: Modifiers) {
        self.record(&format!(
            "modifiers ctrl={} alt={} shift={}",
            modifiers.ctrl, modifiers.alt, modifiers.shift
        ));
    }
}

impl PointerHandler for PointerLockProbe {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _pointer: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    self.enter_serial = Some(serial);
                    self.entered = true;
                    self.record(&format!("enter {x:.1} {y:.1}"));
                }
                PointerEventKind::Motion { .. } => {
                    self.record(&format!("motion {x:.1} {y:.1}"));
                }
                PointerEventKind::Press { button, .. } => {
                    self.record(&format!("button_down {button}"))
                }
                PointerEventKind::Release { button, .. } => {
                    self.record(&format!("button_up {button}"))
                }
                PointerEventKind::Axis { vertical, .. } => {
                    self.record(&format!("axis {} {}", vertical.absolute, vertical.discrete))
                }
                PointerEventKind::Leave { .. } => {
                    self.entered = false;
                    self.record("leave");
                }
            }
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for PointerLockProbe {
    fn event(
        state: &mut Self,
        _lock: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => {
                state.record("held");
                if let Err(error) = marker(&state.state_directory, HELD_MARKER, "locked\n") {
                    state.fail(error);
                }
            }
            zwp_locked_pointer_v1::Event::Unlocked => {
                state.record("released");
                if let Err(error) = marker(&state.state_directory, RELEASED_MARKER, "unlocked\n") {
                    state.fail(error);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for PointerLockProbe {
    fn event(
        state: &mut Self,
        _relative: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            state.record(&format!(
                "relative {dx:.3} {dy:.3} {dx_unaccel:.3} {dy_unaccel:.3}"
            ));
        }
    }
}

wayland_client::delegate_noop!(PointerLockProbe: ignore ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(PointerLockProbe: ignore ZwpRelativePointerManagerV1);
wayland_client::delegate_noop!(PointerLockProbe: ignore WpCursorShapeManagerV1);
wayland_client::delegate_noop!(PointerLockProbe: ignore WpCursorShapeDeviceV1);

fixture_probe::impl_compositor_handler!(PointerLockProbe);
fixture_probe::impl_seat_handler!(PointerLockProbe);
fixture_probe::impl_keyboard_handler!(PointerLockProbe);
fixture_probe::impl_probe_registry!(PointerLockProbe; shm; OutputState, SeatState);

fn arguments() -> Result<PathBuf> {
    let mut state_directory = None;
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--pointer-lock") => {}
            Some("--state-directory") => {
                ensure!(state_directory.is_none(), "duplicate --state-directory");
                state_directory = Some(PathBuf::from(
                    arguments
                        .next()
                        .context("missing --state-directory value")?,
                ));
            }
            other => bail!("unexpected pointer lock probe argument {other:?}"),
        }
    }
    let state_directory = state_directory.context("missing --state-directory")?;
    probe_support::ensure_state_directory(&state_directory, "pointer lock probe")?;
    Ok(state_directory)
}

pub fn run() -> Result<()> {
    let state_directory = arguments()?;
    let events = OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_directory.join(EVENT_LOG))
        .context("open the pointer lock probe event log")?;
    let mut wl = probe_support::WaylandLoop::<PointerLockProbe>::connect("pointer lock probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "the pointer lock probe")?;
    let constraints = wl
        .globals
        .bind::<ZwpPointerConstraintsV1, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted zwp_pointer_constraints_v1")?;
    let relative_pointers = wl
        .globals
        .bind::<ZwpRelativePointerManagerV1, _, _>(&wl.queue, 1..=1, ())
        .context("SeedDesk omitted zwp_relative_pointer_manager_v1")?;
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::None,
        "SeedDesk pointer lock probe",
        Some("org.seeddesk.PointerLockProbe"),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let pool = SlotPool::new((WINDOW_WIDTH * WINDOW_HEIGHT * 4) as usize, &shm)
        .context("create pointer lock probe shared-memory pool")?;

    let mut probe = PointerLockProbe {
        state_directory,
        events,
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        compositor,
        shell,
        window,
        companion: None,
        companion_size: None,
        companion_needs_draw: false,
        companion_mapped: false,
        constraints,
        relative_pointers,
        pointer: None,
        cursor_shapes: wl
            .globals
            .bind::<WpCursorShapeManagerV1, _, _>(&wl.queue, 1..=1, ())
            .context("SeedDesk omitted wp_cursor_shape_manager_v1")?,
        cursor_device: None,
        enter_serial: None,
        cursor_request: String::new(),
        keyboard: None,
        frames: 0,
        frame_pending: false,
        fullscreen_asked: false,
        relative: None,
        lock: None,
        hinted: false,
        configured_size: None,
        needs_draw: false,
        mapped: false,
        entered: false,
        exit: false,
        failure: None,
    };
    let deadline =
        POINTER_LOCK_LIFETIME.deadline(if probe.state_directory.join("animate").exists() {
            Duration::from_secs(600)
        } else {
            TIMEOUT
        });
    while !probe.exit
        && !POINTER_LOCK_LIFETIME.expired(deadline)
        && !probe.state_directory.join("stop").exists()
    {
        wl.event_loop
            .dispatch(MARKER_INTERVAL, &mut probe)
            .context("dispatch pointer lock probe Wayland events")?;
        if !probe.frame_pending && probe.state_directory.join("animate").exists() {
            probe.window.wl_surface().frame(
                &wl.queue,
                smithay_client_toolkit::compositor::FrameCallbackData(
                    probe.window.wl_surface().clone(),
                ),
            );
            probe.frame_pending = true;
            probe.needs_draw = true;
        }
        probe.draw();
        if probe.mapped
            && !probe.fullscreen_asked
            && probe.state_directory.join("fullscreen").exists()
        {
            probe.window.set_fullscreen(None);
            probe.fullscreen_asked = true;
            probe.record("fullscreen-requested");
        }
        probe.hold_the_pointer(&wl.queue);
        probe.hint_the_cursor();
        probe.open_another_window(&wl.queue);
        probe.request_cursor();
        wl.connection
            .flush()
            .context("flush the pointer lock probe's requests")?;
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    Ok(())
}
