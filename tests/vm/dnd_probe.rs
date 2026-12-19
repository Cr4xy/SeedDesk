//! Three-role Wayland DnD probe (source, target, tear-off): tests data-device Copy transfers with a
//! client icon and xdg_toplevel_drag tear-offs, reverting on cancel-without-drop and logging event
//! order.

use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use smithay_client_toolkit::{
    compositor::CompositorState,
    data_device_manager::{
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{DataSourceHandler, DragSource},
        DataDeviceManagerState, WritePipe,
    },
    output::OutputState,
    reexports::protocols::xdg::toplevel_drag::v1::client::{
        xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1,
        xdg_toplevel_drag_v1::XdgToplevelDragV1,
    },
    registry::RegistryState,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT},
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
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource, wl_pointer::WlPointer, wl_seat::WlSeat, wl_surface,
    },
    Connection, QueueHandle,
};

use crate::fixture_probe::{self, probe_support};

const WINDOW_WIDTH: i32 = 320;
const WINDOW_HEIGHT: i32 = 240;
const ICON_SIZE: i32 = 48;
const MIME_TYPE: &str = "text/uri-list";
/// What a drag that is carrying a window offers. Nothing else on the desktop
/// takes it, which is the whole point: the window has to survive being
/// dropped where nothing wanted the drag itself.
const TEAR_OFF_MIME_TYPE: &str = "application/x-seeddesk-tear-off";
/// The colour of the window a tear-off carries, which no other window this
/// probe draws ever uses. wl_shm ARGB8888 is little-endian BGRA in memory.
const TORN_OFF_PIXEL: [u8; 4] = [90, 200, 240, 255];
const TORN_OFF_WIDTH: i32 = 240;
const TORN_OFF_HEIGHT: i32 = 180;
const TORN_OFF_GRAB_X: i32 = TORN_OFF_WIDTH / 2;
const TORN_OFF_GRAB_Y: i32 = 16;
const PAYLOAD: &[u8] = b"file:///tmp/seeddesk-dnd%20payload.txt\r\n";
// The harness ends a probe by finishing its drop or by killing it; this is
// only the safety net for a harness that never does either. A loaded host
// stretches every step between the probe mapping and the drop, so the net
// sits well clear of any wait the harness is written to spend.
const TIMEOUT: Duration = Duration::from_secs(180);
/// The safety net for a harness that never tells the DnD probe to exit.
const DND_LIFETIME: seeddesk::clock::Watchdog =
    seeddesk::clock::Watchdog::named("vm_probe.dnd_lifetime");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Source,
    Target,
    TearOff,
}

impl Role {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "source" => Ok(Self::Source),
            "target" => Ok(Self::Target),
            "tear-off" => Ok(Self::TearOff),
            _ => bail!("unknown DnD probe role {value:?}"),
        }
    }

    fn app_id(self) -> &'static str {
        match self {
            Self::Source => "org.seeddesk.DndSourceProbe",
            Self::Target => "org.seeddesk.DndTargetProbe",
            Self::TearOff => "org.seeddesk.DndTearOffProbe",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Source => "SeedDesk drag source probe",
            Self::Target => "SeedDesk drop target probe",
            Self::TearOff => "SeedDesk tear-off probe",
        }
    }

    /// A window colour that never uses the drag icon's exact magenta.
    fn window_pixel(self) -> [u8; 4] {
        match self {
            // wl_shm ARGB8888 is little-endian BGRA in memory.
            Self::Source => [48, 76, 180, 255],
            Self::Target => [74, 154, 68, 255],
            Self::TearOff => [160, 90, 60, 255],
        }
    }

    fn drag_mime_type(self) -> &'static str {
        match self {
            Self::TearOff => TEAR_OFF_MIME_TYPE,
            _ => MIME_TYPE,
        }
    }
}

fn marker(directory: &Path, name: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    probe_support::write_marker(directory, name, contents, "DnD probe")
}

/// Appends a source event to an ordered log because event order matters: a drop announced after
/// cancellation arrives after the torn-off window was already taken back.
fn record_source_event(directory: &Path, name: &str) -> Result<()> {
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join("source-events"))
        .context("open DnD probe source event log")?;
    writeln!(log, "{name}").context("append DnD probe source event")
}

fn publish_received_after_roundtrip(
    directory: &Path,
    bytes: &[u8],
    roundtrip: impl FnOnce() -> Result<()>,
) -> Result<()> {
    roundtrip().context("wait for the compositor to process the finished data offer")?;
    marker(directory, "received", bytes)
}

fn publish_entered_after_roundtrip(
    directory: &Path,
    roundtrip: impl FnOnce() -> Result<()>,
) -> Result<()> {
    roundtrip().context("wait for the compositor to process the accepted data offer")?;
    marker(directory, "entered", MIME_TYPE)
}

struct DndProbe {
    role: Role,
    state_directory: PathBuf,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shell: XdgShell,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    data_device_manager: DataDeviceManagerState,
    data_device: Option<DataDevice>,
    pointer: Option<WlPointer>,
    drag_source: Option<DragSource>,
    drag_icon: Option<wl_surface::WlSurface>,
    /// The extension that lets one drag carry a window. A tear-off makes its
    /// object before the drag begins, exactly as the protocol requires.
    toplevel_drag_manager: Option<XdgToplevelDragManagerV1>,
    toplevel_drag: Option<XdgToplevelDragV1>,
    torn_off: Option<Window>,
    torn_off_size: Option<(i32, i32)>,
    torn_off_needs_draw: bool,
    /// Whether the desktop has said the drop physically happened. A drag
    /// refused after that keeps the window it was carrying; one refused
    /// without it never dropped at all, and takes the window back.
    drop_announced: bool,
    /// Roundtrip outside the callback before exiting/publishing received so the compositor
    /// processes finish and sends dnd_finished.
    drop_awaiting_roundtrip: Option<Vec<u8>>,
    /// Wait for a roundtrip before publishing entered so the harness doesn't release the drag
    /// before negotiation completes.
    enter_awaiting_roundtrip: bool,
    configured_size: Option<(i32, i32)>,
    needs_draw: bool,
    mapped: bool,
    exit: bool,
    failure: Option<String>,
}

impl DndProbe {
    fn fail(&mut self, error: impl std::fmt::Display) {
        if self.failure.is_none() {
            self.failure = Some(error.to_string());
        }
        self.exit = true;
    }

    fn tick(&mut self) {
        self.draw_torn_off();
        if !self.needs_draw {
            return;
        }
        let Some((width, height)) = self.configured_size else {
            return;
        };
        let pixel = self.role.window_pixel();
        if !self.paint(self.window.clone(), width, height, pixel) {
            return;
        }
        self.needs_draw = false;
        if !self.mapped {
            self.mapped = true;
            if let Err(error) = marker(&self.state_directory, "mapped", self.role.app_id()) {
                self.fail(error);
            }
        }
    }

    fn paint(&mut self, window: Window, width: i32, height: i32, pixel: [u8; 4]) -> bool {
        if let Err(error) = probe_support::draw_solid_window(
            &mut self.pool,
            &window,
            (width, height),
            None,
            pixel,
            "probe window",
        ) {
            self.fail(format!("{error:#}"));
            return false;
        }
        true
    }

    fn draw_torn_off(&mut self) {
        if !self.torn_off_needs_draw {
            return;
        }
        let (Some(window), Some((width, height))) = (self.torn_off.clone(), self.torn_off_size)
        else {
            return;
        };
        if !self.paint(window, width, height, TORN_OFF_PIXEL) {
            return;
        }
        self.torn_off_needs_draw = false;
        if let Err(error) = marker(&self.state_directory, "torn-off-mapped", "torn-off\n") {
            self.fail(error);
        }
    }

    /// Makes the window the drag is carrying and hands it to the drag before
    /// it is mapped, which is the order the protocol names: the desktop is
    /// told what to move before there is anything on screen to move.
    fn detach_window(&mut self, queue: &QueueHandle<Self>) {
        let Some(drag) = self.toplevel_drag.as_ref() else {
            self.fail("the tear-off began no window-carrying drag");
            return;
        };
        if self.torn_off.is_some() {
            return;
        }
        let surface = self.compositor.create_surface(queue);
        let window = self
            .shell
            .create_window(surface, WindowDecorations::None, queue);
        window.set_title("SeedDesk torn-off window");
        window.set_app_id(self.role.app_id());
        window.set_min_size(Some((TORN_OFF_WIDTH as u32, TORN_OFF_HEIGHT as u32)));
        window.set_max_size(Some((TORN_OFF_WIDTH as u32, TORN_OFF_HEIGHT as u32)));
        drag.attach(window.xdg_toplevel(), TORN_OFF_GRAB_X, TORN_OFF_GRAB_Y);
        window.commit();
        self.torn_off = Some(window);
        if let Err(error) = marker(&self.state_directory, "window-attached", "attached\n") {
            self.fail(error);
        }
    }

    fn discard_torn_off_window(&mut self) -> bool {
        self.torn_off_needs_draw = false;
        self.torn_off_size = None;
        self.torn_off.take().is_some()
    }

    fn revert_torn_off_window(&mut self) {
        if !self.discard_torn_off_window() {
            return;
        }
        if let Err(error) = marker(&self.state_directory, "reverted", "reverted\n") {
            self.fail(error);
        }
    }

    fn is_torn_off_window(&self, window: &Window) -> bool {
        self.torn_off
            .as_ref()
            .is_some_and(|candidate| candidate.wl_surface() == window.wl_surface())
    }

    fn begin_drag(&mut self, queue: &QueueHandle<Self>, serial: u32) {
        if self.drag_source.is_some() {
            return;
        }
        match self.role {
            Role::Source => self.begin_file_drag(queue, serial),
            Role::TearOff => self.begin_window_carrying_drag(queue, serial),
            Role::Target => {}
        }
    }

    fn begin_window_carrying_drag(&mut self, queue: &QueueHandle<Self>, serial: u32) {
        let Some(device) = self.data_device.as_ref() else {
            self.fail("the tear-off has no Wayland data device");
            return;
        };
        let Some(manager) = self.toplevel_drag_manager.as_ref() else {
            self.fail("SeedDesk omitted xdg-toplevel-drag-v1");
            return;
        };
        let source = self.data_device_manager.create_drag_and_drop_source(
            queue,
            [TEAR_OFF_MIME_TYPE],
            DndAction::Move,
        );
        let drag = manager.get_xdg_toplevel_drag(source.inner(), queue, ());
        source.start_drag(device, self.window.wl_surface(), None, serial);
        self.toplevel_drag = Some(drag);
        self.drag_source = Some(source);
        if let Err(error) = marker(&self.state_directory, "drag-started", TEAR_OFF_MIME_TYPE) {
            self.fail(error);
            return;
        }
        self.detach_window(queue);
    }

    fn begin_file_drag(&mut self, queue: &QueueHandle<Self>, serial: u32) {
        let Some(device) = self.data_device.as_ref() else {
            self.fail("the source has no Wayland data device");
            return;
        };
        let icon = self.compositor.create_surface(queue);
        // Exact opaque magenta, deliberately absent from both probe windows.
        if let Err(error) = probe_support::attach_solid_shm(
            &mut self.pool,
            &icon,
            (ICON_SIZE, ICON_SIZE),
            None,
            [255, 0, 255, 255],
            "drag icon",
        ) {
            self.fail(format!("{error:#}"));
            return;
        }
        icon.commit();

        let source = self.data_device_manager.create_drag_and_drop_source(
            queue,
            [MIME_TYPE],
            DndAction::Copy,
        );
        source.start_drag(device, self.window.wl_surface(), Some(&icon), serial);
        self.drag_icon = Some(icon);
        self.drag_source = Some(source);
        if let Err(error) = marker(&self.state_directory, "drag-started", MIME_TYPE) {
            self.fail(error);
        }
    }

    fn is_own_drag(&self, source: &WlDataSource) -> bool {
        self.drag_source
            .as_ref()
            .is_some_and(|candidate| candidate.inner() == source)
    }

    fn current_offer(&self, device: &WlDataDevice) -> Option<DragOffer> {
        self.data_device
            .as_ref()
            .filter(|candidate| candidate.inner() == device)
            .and_then(|candidate| candidate.data().drag_offer())
    }
}

impl WindowHandler for DndProbe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.is_torn_off_window(window) {
            self.discard_torn_off_window();
            return;
        }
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
        if self.is_torn_off_window(window) {
            self.torn_off_size = Some(probe_support::configured_size(
                &configure,
                TORN_OFF_WIDTH,
                TORN_OFF_HEIGHT,
            ));
            self.torn_off_needs_draw = true;
            return;
        }
        self.configured_size = Some(probe_support::configured_size(
            &configure,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
        ));
        self.needs_draw = true;
    }
}

impl probe_support::ProbeSeat for DndProbe {
    fn on_new_capability(
        &mut self,
        queue: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seat_state.get_pointer(queue, &seat) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(error) => self.fail(format!("bind probe pointer: {error}")),
            }
        }
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(queue, &seat));
        }
    }

    fn on_remove_capability(&mut self, capability: Capability) {
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }

    fn on_remove_seat(&mut self) {
        self.data_device = None;
    }
}

impl PointerHandler for DndProbe {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        queue: &QueueHandle<Self>,
        _pointer: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.window.wl_surface() {
                continue;
            }
            if let PointerEventKind::Press { button, serial, .. } = event.kind {
                if button == BTN_LEFT {
                    self.begin_drag(queue, serial);
                }
            }
        }
    }
}

impl DataDeviceHandler for DndProbe {
    fn enter(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        device: &WlDataDevice,
        _x: f64,
        _y: f64,
        _surface: &wl_surface::WlSurface,
    ) {
        if self.role != Role::Target {
            return;
        }
        let Some(offer) = self.current_offer(device) else {
            return;
        };
        let offered =
            offer.with_mime_types(|mime_types| mime_types.iter().any(|mime| mime == MIME_TYPE));
        offer.accept_mime_type(offer.serial, offered.then(|| MIME_TYPE.to_owned()));
        if offered {
            offer.set_actions(DndAction::Copy, DndAction::Copy);
            self.enter_awaiting_roundtrip = true;
        }
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _device: &WlDataDevice,
    ) {
    }

    fn motion(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _device: &WlDataDevice,
        _x: f64,
        _y: f64,
    ) {
    }

    fn selection(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _device: &WlDataDevice,
    ) {
    }

    fn drop_performed(
        &mut self,
        connection: &Connection,
        _queue: &QueueHandle<Self>,
        device: &WlDataDevice,
    ) {
        if self.role != Role::Target {
            return;
        }
        let Some(offer) = self.current_offer(device) else {
            self.fail("the target received drop without an offer");
            return;
        };
        if offer.selected_action != DndAction::Copy {
            self.fail(format!(
                "the target drop selected {:?} rather than Copy",
                offer.selected_action
            ));
            offer.destroy();
            return;
        }
        let mut pipe = match offer.receive(MIME_TYPE.to_owned()) {
            Ok(pipe) => pipe,
            Err(error) => {
                self.fail(format!("receive dropped URI list: {error}"));
                offer.destroy();
                return;
            }
        };
        if let Err(error) = connection.flush() {
            self.fail(format!("flush URI-list receive request: {error}"));
            offer.destroy();
            return;
        }
        let mut bytes = Vec::new();
        if let Err(error) = pipe.read_to_end(&mut bytes) {
            self.fail(format!("read dropped URI list: {error}"));
            offer.destroy();
            return;
        }
        offer.finish();
        offer.destroy();
        if let Err(error) = connection.flush() {
            self.fail(format!("finish dropped URI-list offer: {error}"));
            return;
        }
        self.drop_awaiting_roundtrip = Some(bytes);
    }
}

impl DataOfferHandler for DndProbe {
    fn source_actions(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        offer: &mut DragOffer,
        _actions: DndAction,
    ) {
        if self.role == Role::Target {
            offer.set_actions(DndAction::Copy, DndAction::Copy);
        }
    }

    fn selected_action(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _offer: &mut DragOffer,
        action: DndAction,
    ) {
        if self.role == Role::Target && action == DndAction::Copy {
            if let Err(error) = marker(&self.state_directory, "copy-selected", "copy\n") {
                self.fail(error);
            }
        }
    }
}

impl DataSourceHandler for DndProbe {
    fn accept_mime(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        _source: &WlDataSource,
        _mime: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        pipe: WritePipe,
    ) {
        if !self.is_own_drag(source) || mime != self.role.drag_mime_type() {
            return;
        }
        let mut file = fs::File::from(OwnedFd::from(pipe));
        if let Err(error) = file.write_all(PAYLOAD) {
            self.fail(format!("write dragged URI list: {error}"));
            return;
        }
        if let Err(error) = marker(&self.state_directory, "uri-list-requested", PAYLOAD) {
            self.fail(error);
        }
    }

    fn cancelled(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        if !self.is_own_drag(source) {
            return;
        }
        if let Err(error) = record_source_event(&self.state_directory, "cancelled") {
            self.fail(error);
            return;
        }
        if self.role != Role::TearOff {
            self.fail("the compositor cancelled the drag");
            return;
        }
        if let Err(error) = marker(&self.state_directory, "cancelled", "cancelled\n") {
            self.fail(error);
            return;
        }
        // Nothing took the drag. Whether that ends the tear-off depends
        // entirely on whether the desktop already said the drop happened.
        if !self.drop_announced {
            self.revert_torn_off_window();
        }
    }

    fn dnd_dropped(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        if !self.is_own_drag(source) {
            return;
        }
        self.drop_announced = true;
        if let Err(error) = record_source_event(&self.state_directory, "drop-performed") {
            self.fail(error);
            return;
        }
        if let Err(error) = marker(&self.state_directory, "drop-performed", "drop\n") {
            self.fail(error);
        }
    }

    fn dnd_finished(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        source: &WlDataSource,
    ) {
        if !self.is_own_drag(source) {
            return;
        }
        if let Err(error) = record_source_event(&self.state_directory, "finished") {
            self.fail(error);
            return;
        }
        if let Err(error) = marker(&self.state_directory, "finished", "finished\n") {
            self.fail(error);
            return;
        }
        // A tear-off stays up afterwards so the window it kept can be seen.
        if self.role != Role::TearOff {
            self.exit = true;
        }
    }

    fn action(
        &mut self,
        _connection: &Connection,
        _queue: &QueueHandle<Self>,
        source: &WlDataSource,
        action: DndAction,
    ) {
        if self.is_own_drag(source) && action == DndAction::Copy {
            if let Err(error) = marker(&self.state_directory, "copy-action", "copy\n") {
                self.fail(error);
            }
        }
    }
}

fixture_probe::impl_noop_compositor_handler!(DndProbe);
fixture_probe::impl_seat_handler!(DndProbe);
fixture_probe::impl_probe_registry!(DndProbe; shm; OutputState, SeatState);
wayland_client::delegate_noop!(DndProbe: XdgToplevelDragManagerV1);
wayland_client::delegate_noop!(DndProbe: XdgToplevelDragV1);

fn arguments() -> Result<(Role, PathBuf)> {
    let mut arguments = std::env::args().skip(1);
    ensure!(
        arguments.next().as_deref() == Some("--dnd-role"),
        "missing --dnd-role"
    );
    let role = Role::parse(&arguments.next().context("missing DnD role")?)?;
    ensure!(
        arguments.next().as_deref() == Some("--state-directory"),
        "missing --state-directory"
    );
    let directory = PathBuf::from(arguments.next().context("missing DnD state directory")?);
    ensure!(arguments.next().is_none(), "unexpected DnD probe argument");
    probe_support::ensure_state_directory(&directory, "DnD")?;
    Ok((role, directory))
}

pub fn run() -> Result<()> {
    let (role, state_directory) = arguments()?;
    let mut wl = probe_support::WaylandLoop::<DndProbe>::connect("DnD probe")?;
    let (compositor, shell, shm) =
        probe_support::bind_compositor_shell_shm(&wl.globals, &wl.queue, "DnD")?;
    let data_device_manager = DataDeviceManagerState::bind(&wl.globals, &wl.queue)
        .context("SeedDesk omitted wl_data_device_manager")?;
    let toplevel_drag_manager = match role {
        Role::TearOff => Some(
            wl.globals
                .bind::<XdgToplevelDragManagerV1, _, _>(&wl.queue, 1..=1, ())
                .context("SeedDesk omitted xdg-toplevel-drag-v1")?,
        ),
        _ => None,
    };
    let window = probe_support::create_probe_window(
        &compositor,
        &shell,
        &wl.queue,
        WindowDecorations::None,
        role.title(),
        Some(role.app_id()),
        (WINDOW_WIDTH, WINDOW_HEIGHT),
    );
    let pool = SlotPool::new((WINDOW_WIDTH * WINDOW_HEIGHT * 4) as usize, &shm)
        .context("create DnD probe SHM pool")?;

    let mut probe = DndProbe {
        role,
        state_directory,
        registry_state: RegistryState::new(&wl.globals),
        seat_state: SeatState::new(&wl.globals, &wl.queue),
        output_state: OutputState::new(&wl.globals, &wl.queue),
        compositor,
        shell,
        shm,
        pool,
        window,
        data_device_manager,
        data_device: None,
        pointer: None,
        drag_source: None,
        drag_icon: None,
        drop_awaiting_roundtrip: None,
        enter_awaiting_roundtrip: false,
        configured_size: None,
        toplevel_drag_manager,
        toplevel_drag: None,
        torn_off: None,
        torn_off_size: None,
        torn_off_needs_draw: false,
        drop_announced: false,
        needs_draw: false,
        mapped: false,
        exit: false,
        failure: None,
    };

    let deadline = DND_LIFETIME.deadline(TIMEOUT);
    while !probe.exit && !DND_LIFETIME.expired(deadline) {
        wl.event_loop
            .dispatch(Duration::from_millis(10), &mut probe)
            .context("dispatch DnD probe Wayland events")?;
        probe.tick();
        if std::mem::take(&mut probe.enter_awaiting_roundtrip) {
            let entered = publish_entered_after_roundtrip(&probe.state_directory, || {
                wl.connection.roundtrip()?;
                Ok(())
            });
            if let Err(error) = entered {
                probe.fail(error);
            }
        }
        if let Some(bytes) = probe.drop_awaiting_roundtrip.take() {
            let completion =
                publish_received_after_roundtrip(&probe.state_directory, &bytes, || {
                    wl.connection.roundtrip()?;
                    Ok(())
                });
            if let Err(error) = completion {
                probe.fail(error);
            } else {
                probe.exit = true;
            }
        }
        wl.connection.flush().context("flush DnD probe requests")?;
    }
    if let Some(failure) = probe.failure {
        bail!(failure);
    }
    ensure!(probe.exit, "DnD {:?} probe timed out", probe.role);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_target_announces_entry_only_after_acceptance_was_processed() {
        let directory = tempfile::tempdir().unwrap();
        let acknowledged = Cell::new(false);

        publish_entered_after_roundtrip(directory.path(), || {
            assert!(
                !directory.path().join("entered").exists(),
                "the harness must not release the drag before the compositor sees acceptance"
            );
            acknowledged.set(true);
            Ok(())
        })
        .unwrap();

        assert!(acknowledged.get());
        assert_eq!(
            fs::read(directory.path().join("entered")).unwrap(),
            MIME_TYPE.as_bytes()
        );
    }

    #[test]
    fn a_target_publishes_received_only_after_finish_was_processed() {
        let directory = tempfile::tempdir().unwrap();
        let acknowledged = Cell::new(false);

        publish_received_after_roundtrip(directory.path(), PAYLOAD, || {
            assert!(
                !directory.path().join("received").exists(),
                "the harness must not announce completion before the compositor's acknowledgement"
            );
            acknowledged.set(true);
            Ok(())
        })
        .unwrap();

        assert!(acknowledged.get());
        assert_eq!(
            fs::read(directory.path().join("received")).unwrap(),
            PAYLOAD
        );
    }
}
