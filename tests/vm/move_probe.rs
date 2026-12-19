//! VM move probe: triggers xdg_toplevel.move on pointer press and logs pointer events with
//! surface-local coordinates. Guards against compositors continuing to send pointer motion during a
//! move, violating xdg_toplevel.move focus-loss rules and hover-lighting CSD titlebar controls.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use smithay_client_toolkit::{
    output::OutputState,
    registry::RegistryState,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatState,
    },
    shell::{
        xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm},
};
use wayland_client::{
    protocol::{wl_pointer::WlPointer, wl_seat::WlSeat},
    Connection, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const WINDOW_WIDTH: i32 = 300;
const WINDOW_HEIGHT: i32 = 220;
/// wl_shm ARGB8888 is little-endian BGRA in memory. Nothing else this desktop
/// draws wears it, so a frame can say where this window stands.
const WINDOW_PIXEL: [u8; 4] = [74, 39, 196, 255];
/// evdev BTN_LEFT
const CARRY_BUTTON: u32 = 0x110;
const TIMEOUT: Duration = Duration::from_secs(180);
/// The safety net for a harness that never tells the move probe to exit.
const MOVE_LIFETIME: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.move_lifetime");
const DISPATCH_INTERVAL: Duration = Duration::from_millis(50);

const ASKED_MARKER: &str = "asked";
const LEFT_MARKER: &str = "left";
const RETURNED_MARKER: &str = "returned";
const EVENTS_FILE: &str = "pointer-events";
/// Event-log cap: the harness checks event count rather than the full trail, so 512 is chosen to
/// far exceed the handful of events a compliant move sends.
const MAX_EVENTS: usize = 512;

fn marker(directory: &Path, name: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "move probe")
}

struct MoveProbe {
    state_directory: PathBuf,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    events: Vec<String>,
    configured_size: Option<(i32, i32)>,
    needs_draw: bool,
    mapped: bool,
    asked: bool,
    left: bool,
    returned: bool,
    exit: bool,
    failure: Option<String>,
}

impl MoveProbe {
    fn fail(&mut self, error: impl std::fmt::Display) {
        if self.failure.is_none() {
            self.failure = Some(error.to_string());
        }
        self.exit = true;
    }

    /// Writes down one thing the pointer said, with the whole trail rewritten
    /// after it: the check reads this file while the gesture is still going on,
    /// so what it reads has to be complete rather than half-appended.
    fn note(&mut self, event: String) {
        self.events.push(event);
        if self.events.len() > MAX_EVENTS {
            self.events.remove(0);
        }
        let trail = self.events.join("\n") + "\n";
        if let Err(error) =
            seeddesk_atomic_file::write(self.state_directory.join(EVENTS_FILE), trail)
        {
            self.fail(format!("write move probe pointer events: {error}"));
        }
    }

    fn draw(&mut self) {
        if !self.needs_draw {
            return;
        }
        let Some(size) = self.configured_size else {
            return;
        };
        if let Err(error) = probe_support::draw_solid_window(
            &mut self.pool,
            &self.window,
            size,
            None,
            WINDOW_PIXEL,
            "move probe",
        ) {
            self.fail(format!("{error:#}"));
            return;
        }
        self.needs_draw = false;
        if !self.mapped {
            self.mapped = true;
            if let Err(error) = marker(&self.state_directory, "mapped", "move\n") {
                self.fail(error);
            }
        }
    }

    /// Triggers xdg_toplevel.move only on the first press so repeated presses during the gesture do
    /// not muddy the measurement.
    fn ask_for_the_move(&mut self, serial: u32) {
        if self.asked {
            return;
        }
        let Some(seat) = self.seat.clone() else {
            self.fail("the move probe has no seat to name in its move request");
            return;
        };
        self.window.move_(&seat, serial);
        self.asked = true;
        if let Err(error) = marker(&self.state_directory, ASKED_MARKER, "asked\n") {
            self.fail(error);
        }
    }
}

impl WindowHandler for MoveProbe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let size = probe_support::configured_size(&configure, WINDOW_WIDTH, WINDOW_HEIGHT);
        if self.configured_size != Some(size) {
            self.configured_size = Some(size);
        }
        self.needs_draw = true;
    }
}

impl probe_support::ProbeSeat for MoveProbe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(queue, &seat) {
                Ok(pointer) => {
                    self.seat = Some(seat);
                    self.pointer = Some(pointer);
                }
                Err(error) => self.fail(format!("take the move probe's pointer: {error}")),
            }
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }
}

impl PointerHandler for MoveProbe {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    self.note(format!("enter {x:.1} {y:.1}"));
                    // Only the return after a handed-over press is worth a
                    // marker of its own: it is what says the gesture is over
                    // and the pointer is this client's business again.
                    if self.left && !self.returned {
                        self.returned = true;
                        if let Err(error) =
                            marker(&self.state_directory, RETURNED_MARKER, "returned\n")
                        {
                            self.fail(error);
                        }
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.note("leave".to_owned());
                    if self.asked && !self.left {
                        self.left = true;
                        if let Err(error) = marker(&self.state_directory, LEFT_MARKER, "left\n") {
                            self.fail(error);
                        }
                    }
                }
                PointerEventKind::Motion { .. } => self.note(format!("motion {x:.1} {y:.1}")),
                PointerEventKind::Press { button, serial, .. } => {
                    self.note(format!("press {button} {x:.1} {y:.1}"));
                    if button == CARRY_BUTTON {
                        self.ask_for_the_move(serial);
                    }
                }
                PointerEventKind::Release { button, .. } => self.note(format!("release {button}")),
                PointerEventKind::Axis { .. } => self.note("axis".to_owned()),
            }
        }
    }
}

fixture_probe::impl_noop_compositor_handler!(MoveProbe);
fixture_probe::impl_seat_handler!(MoveProbe);
fixture_probe::impl_probe_registry!(MoveProbe; shm; OutputState, SeatState);

fn state_directory() -> Result<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    ensure!(
        arguments.next().as_deref() == Some(std::ffi::OsStr::new("--window-move")),
        "window move mode was not selected"
    );
    ensure!(
        arguments.next().as_deref() == Some(std::ffi::OsStr::new("--state-directory")),
        "missing --state-directory"
    );
    let directory = PathBuf::from(
        arguments
            .next()
            .context("missing --state-directory value")?,
    );
    ensure!(arguments.next().is_none(), "unexpected move probe argument");
    probe_support::ensure_state_directory(&directory, "move probe")?;
    Ok(directory)
}

pub fn run() -> Result<()> {
    let state_directory = state_directory()?;
    let mut wl = probe_support::WaylandLoop::<MoveProbe>::connect("move probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "the move probe")?;
    // Uses client-only decorations so there is no server title bar and the press reaches the client
    // to invoke xdg_toplevel.move.
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::RequestClient,
        "SeedDesk move probe",
        Some("org.seeddesk.MoveProbe"),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let pool = SlotPool::new((WINDOW_WIDTH * WINDOW_HEIGHT * 4) as usize, &shm)
        .context("create move probe shared-memory pool")?;

    let mut probe = MoveProbe {
        state_directory,
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        shm,
        pool,
        window,
        seat: None,
        pointer: None,
        events: Vec::new(),
        configured_size: None,
        needs_draw: false,
        mapped: false,
        asked: false,
        left: false,
        returned: false,
        exit: false,
        failure: None,
    };
    let deadline = MOVE_LIFETIME.deadline(TIMEOUT);
    while !probe.exit && !MOVE_LIFETIME.expired(deadline) {
        wl.event_loop
            .dispatch(DISPATCH_INTERVAL, &mut probe)
            .context("dispatch move probe Wayland events")?;
        probe.draw();
        wl.connection
            .flush()
            .context("flush the move probe's requests")?;
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    Ok(())
}
