//! A real Wayland client of a headless session, pumped on the test's own
//! thread.
//!
//! A `Probe` speaks the ordinary client protocols a program uses — a shell
//! toplevel with a real shared-memory buffer, the seat's keyboard and pointer,
//! xdg-activation, the clipboard and drag-and-drop data devices — and the
//! desktop's own shell-inlay extension. It records what it is told and does
//! only what the test asks, so a scenario can say exactly what a program did
//! and assert exactly what the compositor answered.
//!
//! It is pumped rather than threaded: [`HeadlessSession::roundtrip`] flushes
//! it, runs broker turns until the compositor has answered a `wl_display.sync`
//! the probe sent after everything else, and dispatches what arrived. Nothing
//! here waits on a clock.
//!
//! A probe can connect as a registered application
//! ([`HeadlessSession::connect_as`]), which is how the broker knows a launched
//! program's connection: the same identity a real launch's process ancestry
//! resolves to.

use super::*;
use ::wayland_client::{
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager,
        wl_data_offer, wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use smithay::reexports::wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use smithay::reexports::wayland_protocols::xdg::{
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
    xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1,
    },
};
use smithay_client_toolkit::reexports::protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    pointer_constraints::zv1::client::{
        zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
        zwp_pointer_constraints_v1::{self, ZwpPointerConstraintsV1},
    },
    presentation_time::client::{
        wp_presentation::WpPresentation,
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    relative_pointer::zv1::client::{
        zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
    },
};
use smithay_client_toolkit::reexports::protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1, xdg_activation_v1,
};
use smithay_client_toolkit::reexports::protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, xdg_toplevel_drag_v1::XdgToplevelDragV1,
};

#[path = "probe_tablet.rs"]
mod tablet_probe;
pub(super) use tablet_probe::TabletProbeChange;

pub(super) use wp_cursor_shape_device_v1::Shape as ProbeCursorShape;

use crate::widget_inspection::{
    widget_payload_parts, WidgetInspectionPayload, WidgetInventoryPayload, WidgetSelection,
    WIDGET_INSPECTOR_PROTOCOL_VERSION,
};
use seeddesk_protocol_clients::widget_inspector::{
    seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1,
    seeddesk_widget_inspector_v1::{self, SeeddeskWidgetInspectorV1},
    seeddesk_widget_pick_v1::{self, SeeddeskWidgetPickV1},
    seeddesk_window_process_pick_v1::{self, SeeddeskWindowProcessPickV1},
};

use seeddesk_protocol_clients::host_card::{
    seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1 as ClientHostCardManager,
    seeddesk_host_card_v1::SeeddeskHostCardV1 as ClientHostCard,
};
use seeddesk_protocol_clients::press_trigger::{
    seeddesk_press_trigger_manager_v1::SeeddeskPressTriggerManagerV1 as ClientPressTriggerManager,
    seeddesk_press_trigger_v1::{self, SeeddeskPressTriggerV1 as ClientPressTrigger},
};
use seeddesk_protocol_clients::shell::{seeddesk_inlay_v1, seeddesk_shell_v1};
use seeddesk_protocol_clients::window_menu::{
    seeddesk_window_menu_manager_v1::SeeddeskWindowMenuManagerV1 as ClientWindowMenuManager,
    seeddesk_window_menu_v1::{self, SeeddeskWindowMenuV1 as ClientWindowMenu},
};

#[derive(Clone, Debug)]
pub(super) struct ProbeIdentity {
    pub(super) application_id: String,
    /// Which launch of that application: two probes with one launch are two
    /// connections of the same running program.
    pub(super) launch: u64,
    /// The generation's correlation value the launch carried, which every
    /// window of it reports back.
    pub(super) launch_context: u64,
    /// The launch may use the clipboard while none of its windows has the
    /// keyboard, as the desktop's saved commands may.
    pub(super) clipboard_without_focus: bool,
    pub(super) desktop_tools: bool,
}

impl ProbeIdentity {
    pub(super) fn new(application_id: &str, launch: u64) -> Self {
        Self {
            application_id: application_id.to_owned(),
            launch,
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeSurface {
    Window(usize),
    Popup(usize),
}

/// Input as the client received it, retaining the surface named by the most
/// recent enter. The older window-only events below remain useful to callers
/// that do not open popups; this record never attributes popup input to a root.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ProbeSurfaceEvent {
    KeyboardEnter(ProbeSurface),
    KeyboardLeave(ProbeSurface),
    Key {
        surface: Option<ProbeSurface>,
        key: u32,
        pressed: bool,
    },
    PointerEnter(ProbeSurface),
    PointerLeave(ProbeSurface),
    PointerAt {
        surface: ProbeSurface,
        x: f64,
        y: f64,
    },
    Relative {
        surface: Option<ProbeSurface>,
        dx: f64,
        dy: f64,
        dx_unaccelerated: f64,
        dy_unaccelerated: f64,
    },
    Button {
        surface: Option<ProbeSurface>,
        button: u32,
        pressed: bool,
        serial: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ProbeEvent {
    Presented(u32),
    Discarded(u32),
    KeyboardEnter {
        window: usize,
    },
    KeyboardLeave {
        window: usize,
    },
    Key {
        key: u32,
        pressed: bool,
        serial: u32,
    },
    PointerEnter {
        window: usize,
        serial: u32,
    },
    PointerLeave {
        window: usize,
    },
    Button {
        button: u32,
        pressed: bool,
        serial: u32,
    },
    /// Where the pointer stands inside the window it is on, as an enter or a
    /// motion told the program.
    PointerAt {
        window: usize,
        x: f64,
        y: f64,
    },
    Relative {
        dx: f64,
        dy: f64,
        dx_unaccelerated: f64,
        dy_unaccelerated: f64,
    },
    PointerLocked,
    PointerUnlocked,
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    SurfaceEnter {
        window: usize,
        output: String,
    },
    SurfaceLeave {
        window: usize,
        output: String,
    },
    TouchDown {
        window: usize,
        id: i32,
        x: f64,
        y: f64,
        serial: u32,
    },
    TouchMotion {
        id: i32,
        x: f64,
        y: f64,
    },
    TouchUp {
        id: i32,
    },
    TouchFrame,
    TouchCancel,
    /// The pointer scrolled whatever it stands on, along one axis, by
    /// `value` of the program's own units: positive down or right.
    Scroll {
        horizontal: bool,
        value: f64,
    },
    /// What made the scroll that follows, as `wl_pointer.axis_source` said:
    /// `true` for a continuous one, a scroll with no wheel steps in it.
    ScrollSource {
        continuous: bool,
    },
    WindowMenuActivated {
        window: usize,
        tag: u32,
    },
    /// A primary press the desktop held back for this window's press trigger.
    PressTriggered {
        window: usize,
    },
}

/// One thing one of a probe's additional pointers ([`Probe::add_pointers`])
/// was told, in the order the whole connection was told it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ProbePointerCopyEvent {
    Enter { serial: u32, x: f64, y: f64 },
    Motion { x: f64, y: f64 },
    Frame,
    Left,
    Pressed,
}

/// One configure a toplevel was sent: the size it was offered (zero where the
/// program may choose) and the states it was told it is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProbeConfigure {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) maximized: bool,
    pub(super) fullscreen: bool,
    pub(super) activated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProbeDecorations {
    Desktop,
    /// The program's own, as the Mutator and every toolkit drawing its own
    /// header do: a press on it is the program's, which may hand it to the
    /// desktop as a move.
    Program,
}

pub(super) struct ProbeWindow {
    pub(super) surface: wl_surface::WlSurface,
    pub(super) _xdg: xdg_surface::XdgSurface,
    pub(super) toplevel: xdg_toplevel::XdgToplevel,
    size: (i32, i32),
    configured: bool,
    closed: bool,
    pub(super) close_requested: bool,
    pub(super) close_requests: usize,
    pub(super) configures: Vec<ProbeConfigure>,
    /// The toplevel configure waiting for its surface configure.
    pending: ProbeConfigure,
    pub(super) frames_done: u64,
    pub(super) outputs: BTreeSet<String>,
}

pub(super) struct ProbePopup {
    pub(super) surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    popup: xdg_popup::XdgPopup,
    pub(super) size: (i32, i32),
    /// Where the desktop placed it, relative to its parent's window, and how
    /// large: the last `xdg_popup.configure`.
    pub(super) placed: Option<(i32, i32, i32, i32)>,
    configured: bool,
    pub(super) dismissed: bool,
}

struct ProbeOutput {
    global: u32,
    output: wl_output::WlOutput,
    name: Option<String>,
}

pub(super) struct ProbeInlay {
    surface: wl_surface::WlSurface,
    _inlay: seeddesk_inlay_v1::SeeddeskInlayV1,
    pub(super) size: Option<(i32, i32)>,
}

#[derive(Default)]
pub(super) struct ProbeData {
    pub(super) drag_offer: Option<(wl_data_offer::WlDataOffer, Vec<String>)>,
    pub(super) drag_entered: Option<usize>,
    pub(super) drag_enters: usize,
    pub(super) drag_motions: usize,
    pub(super) dropped: bool,
    pub(super) source_requests: Vec<String>,
    pub(super) source_action: Option<u32>,
    pub(super) source_action_events: usize,
    pub(super) source_dropped: bool,
    pub(super) source_finished: bool,
    pub(super) source_cancelled: bool,
    pub(super) source_events: Vec<&'static str>,
    pub(super) events_by_source: Vec<(wl_data_source::WlDataSource, &'static str)>,
    pub(super) selection: Option<(wl_data_offer::WlDataOffer, Vec<String>)>,
    offers: Vec<(wl_data_offer::WlDataOffer, Vec<String>)>,
    sources: Vec<(wl_data_source::WlDataSource, Vec<u8>)>,
    /// Whether a source asked for its bytes keeps the pipe unanswered, as a
    /// program slow to write its copy does, and the pipes it kept.
    withhold_sends: bool,
    withheld: Vec<(File, Vec<u8>)>,
}

#[derive(Default)]
struct ProbeWidgets {
    inspector: Option<SeeddeskWidgetInspectorV1>,
    inspection: Option<WidgetInspectionPayload>,
    inventory: Option<WidgetInventoryPayload>,
    geometry_observation: Option<u32>,
    pointer_observation: Option<u32>,
    pointer_actions: Vec<ProbeAssistedPointer>,
    call_parts: String,
    calls: Vec<(u32, String)>,
    /// Files passed to its calls, in order, not yet taken by the test.
    call_files: Vec<ProbeCallFile>,
    press_origins: Vec<(u32, u32)>,
}

pub(super) struct ProbeCallFile {
    pub(super) query: u32,
    pub(super) index: u32,
    pub(super) file: std::fs::File,
    pub(super) size: u64,
    pub(super) name: String,
}

/// Exact owner request received on the ordinary v6 connection.
#[derive(Clone, Debug)]
pub(super) struct ProbeAssistedPointer {
    pub(super) request: u32,
    pub(super) observation: u32,
    pub(super) target: String,
    pub(super) revision: u64,
    pub(super) operation: crate::desktop_protocol::PointerOperation,
}

pub(super) struct ProbeWidgetPick {
    proxy: SeeddeskWidgetPickV1,
    parts: String,
    pub(super) chunks: usize,
    pub(super) answer: Option<std::result::Result<WidgetSelection, String>>,
}

pub(super) struct ProbeState {
    pub(super) answer_pings: bool,
    pub(super) pings: Vec<u32>,
    pub(super) window_relations: super::window_relations::ProbeRelations,
    globals: HashMap<String, (u32, u32)>,
    widgets: HashMap<usize, ProbeWidgets>,
    pub(super) widget_queries: Vec<(usize, u32, f64, f64)>,
    pub(super) widget_inventory_requests: Vec<(usize, u32)>,
    pub(super) widget_picks: Vec<ProbeWidgetPick>,
    pub(super) windows: Vec<ProbeWindow>,
    pub(super) events: Vec<ProbeEvent>,
    pub(super) presentation_flags: Vec<(u32, u32)>,
    pub(super) surface_events: Vec<ProbeSurfaceEvent>,
    pub(super) surface_outputs: Vec<(u32, String, bool)>,
    pub(super) fractional_scales: Vec<(u32, u32)>,
    pub(super) activation_tokens: Vec<String>,
    pub(super) data: ProbeData,
    pub(super) inlays: Vec<ProbeInlay>,
    pub(super) popups: Vec<ProbePopup>,
    /// The keyboard's repeat rate and delay, as `wl_keyboard.repeat_info`
    /// last said them: repeats a second, and milliseconds before the first.
    pub(super) repeat_info: Option<(i32, i32)>,
    /// Every keymap the program's one keyboard was sent, in order, as the
    /// XKB text it read: a new keymap reaches the keyboard it already has.
    pub(super) keymaps: Vec<String>,
    /// Every window-process pick the probe asked for, in order: `None`
    /// while it is under way, then the process and its start time the
    /// desktop named, or the reason it gave for naming none.
    pub(super) window_process_picks: Vec<Option<std::result::Result<(u32, u64), String>>>,
    outputs: Vec<ProbeOutput>,
    pointer_window: Option<usize>,
    pointer_surface: Option<ProbeSurface>,
    keyboard_surface: Option<ProbeSurface>,
    synced: bool,
    /// What each additional pointer was told, by its place among them, in
    /// the order the connection was told it.
    pub(super) pointer_copies: Vec<(u32, ProbePointerCopyEvent)>,
    pub(super) input_method: super::input_method::ProbeInputMethod,
    pub(super) tablet_probe: tablet_probe::TabletProbe,
    pub(super) data_control: super::clipboard_data_control::ProbeDataControl,
    pub(super) desktop_tools: super::desktop_tools::ProbeDesktopTools,
}

pub(super) struct Probe {
    connection: Connection,
    queue: EventQueue<ProbeState>,
    pub(super) state: ProbeState,
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    subcompositor: wl_subcompositor::WlSubcompositor,
    shell: xdg_wm_base::XdgWmBase,
    decorations: zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    seat: wl_seat::WlSeat,
    widget_inspector: SeeddeskWidgetInspectorManagerV1,
    activation: xdg_activation_v1::XdgActivationV1,
    data_device: Option<wl_data_device::WlDataDevice>,
    data_device_manager: wl_data_device_manager::WlDataDeviceManager,
    shell_inlays: seeddesk_shell_v1::SeeddeskShellV1,
    window_menus: ClientWindowMenuManager,
    press_triggers: ClientPressTriggerManager,
    host_cards: ClientHostCardManager,
    cursor_shapes: WpCursorShapeManagerV1,
    pointer_constraints: ZwpPointerConstraintsV1,
    relative_pointers: ZwpRelativePointerManagerV1,
    toplevel_drags: XdgToplevelDragManagerV1,
    _relative_pointer: ZwpRelativePointerV1,
    keyboard: wl_keyboard::WlKeyboard,
    pointer: wl_pointer::WlPointer,
    _touch: wl_touch::WlTouch,
    idle_inhibit: ZwpIdleInhibitManagerV1,
    /// The idle inhibitors this probe made, `None` once destroyed.
    inhibitors: Vec<Option<ZwpIdleInhibitorV1>>,
    locked: Option<ZwpLockedPointerV1>,
    /// The picks this probe asked for, held for as long as it runs.
    picks: Vec<SeeddeskWindowProcessPickV1>,
    registry: wl_registry::WlRegistry,
    connecting_process: Option<ConnectingProcess>,
    pointer_copies: Vec<wl_pointer::WlPointer>,
    _relative_pointer_copies: Vec<ZwpRelativePointerV1>,
}

/// A process of the test's own that made a probe's connection and handed it
/// over, kept waiting for as long as the probe runs, so the connection's
/// kernel credentials name a live process that is not the test's.
struct ConnectingProcess {
    child: std::process::Child,
    /// The test's end of the channel the connection came over; ending it
    /// lets the process end, whatever copies of it a fork still holds.
    _control: crate::socket_end::EndOnDrop<UnixStream>,
}

impl Drop for ConnectingProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const CONNECT_AND_HAND_OVER: &str = "import os, socket, sys\n\
if len(sys.argv) > 2:\n    os.setpgid(0, int(sys.argv[2]))\n\
control = socket.socket(fileno=0)\n\
client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n\
client.connect(sys.argv[1])\n\
socket.send_fds(control, [b'c'], [client.fileno()])\n\
client.close()\n\
control.recv(1)\n";

impl HeadlessSession {
    pub(super) fn connect(&mut self) -> Probe {
        self.connect_with(None)
    }

    pub(super) fn connect_as(&mut self, identity: ProbeIdentity) -> Probe {
        self.connect_with(Some(identity))
    }

    /// A client that binds its clipboard only after its window has focus.
    pub(super) fn connect_with_deferred_data_device(&mut self, identity: ProbeIdentity) -> Probe {
        self.connect_with_data_device(Some(identity), false)
    }

    pub(super) fn connect_launch(&mut self, launch: &super::launches::StartedLaunch) -> Probe {
        self.connect_with(Some(ProbeIdentity {
            application_id: launch.application_id.clone(),
            launch: launch.serial,
            launch_context: launch.launch_context,
            clipboard_without_focus: launch.clipboard_without_focus,
            desktop_tools: launch.desktop_tools,
        }))
    }

    /// Connects a probe over the peer end of a connection already inserted
    /// into this session's Wayland display (such as an adopted Xwayland
    /// socketpair).
    pub(super) fn connect_stream(&mut self, stream: UnixStream) -> Probe {
        self.probe_over(stream, None, true)
    }

    fn connect_with(&mut self, identity: Option<ProbeIdentity>) -> Probe {
        self.connect_with_data_device(identity, true)
    }

    fn connect_with_data_device(
        &mut self,
        identity: Option<ProbeIdentity>,
        data_device: bool,
    ) -> Probe {
        let (client, server) = UnixStream::pair().expect("a probe socket pair");
        server
            .set_nonblocking(true)
            .expect("a nonblocking probe socket");
        let identity = identity.map(|identity| ApplicationConnectionIdentity {
            application_id: identity.application_id.clone(),
            // A launch's process-tree root, which no process of this machine
            // is: the harness names the connection, not a process.
            launch_pid: super::launches::launch_pid(identity.launch),
            instance: DesktopApplicationInstance::Launch {
                serial: identity.launch,
            },
            launch_context: identity.launch_context,
            clipboard_without_focus: identity.clipboard_without_focus,
            desktop_tools: identity.desktop_tools,
        });
        admit_headless_client(server, identity, &mut self.runtime);
        self.probe_over(client, None, data_device)
    }

    /// Connects via the session's listening socket from a helper process kept alive for the probe's
    /// lifetime, so kernel credentials name a live non-test PID (`Probe::process_id`) unlike
    /// socketpair probes.
    pub(super) fn connect_from_another_process(&mut self) -> Probe {
        let socket = self.socket.clone();
        self.connect_from_another_process_to(&socket, None)
    }

    pub(super) fn connect_from_another_process_to(
        &mut self,
        socket: &Path,
        group: Option<u32>,
    ) -> Probe {
        let (control, handed_over) = UnixStream::pair().expect("a hand-over socket pair");
        let mut command = std::process::Command::new("/usr/bin/python3");
        command.arg("-c").arg(CONNECT_AND_HAND_OVER).arg(socket);
        if let Some(group) = group {
            command.arg(group.to_string());
        }
        let child = command
            .stdin(std::process::Stdio::from(OwnedFd::from(handed_over)))
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("start the process that connects");
        let mut process = ConnectingProcess {
            child,
            _control: crate::socket_end::EndOnDrop::new(
                control.try_clone().expect("hold the hand-over channel"),
            ),
        };
        control
            .set_nonblocking(true)
            .expect("a nonblocking hand-over channel");
        let mut client = None;
        self.wait_for("a process to connect and hand its connection over", |_| {
            match receive_descriptor(&control) {
                Ok(descriptor) => {
                    client = Some(UnixStream::from(descriptor));
                    true
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        process.child.try_wait().ok().flatten().is_none(),
                        "the connecting process ended before it handed its connection over"
                    );
                    false
                }
                Err(error) => panic!("the connection was not handed over: {error}"),
            }
        });
        let client = client.expect("the wait received the connection");
        client
            .set_nonblocking(false)
            .expect("a blocking probe connection");
        // The session's listening socket adopts the connection on a turn of
        // its own; the probe's first round trip is answered only after it.
        self.probe_over(client, Some(process), true)
    }

    fn probe_over(
        &mut self,
        client: UnixStream,
        connecting_process: Option<ConnectingProcess>,
        create_data_device: bool,
    ) -> Probe {
        let connection = Connection::from_socket(client).expect("connect the probe");
        let mut queue = connection.new_event_queue();
        let handle = queue.handle();
        let registry = connection.display().get_registry(&handle, ());
        let mut state = ProbeState {
            answer_pings: true,
            pings: Vec::new(),
            window_relations: Default::default(),
            globals: HashMap::new(),
            widgets: HashMap::new(),
            widget_queries: Vec::new(),
            widget_inventory_requests: Vec::new(),
            widget_picks: Vec::new(),
            windows: Vec::new(),
            events: Vec::new(),
            presentation_flags: Vec::new(),
            surface_events: Vec::new(),
            surface_outputs: Vec::new(),
            fractional_scales: Vec::new(),
            activation_tokens: Vec::new(),
            data: ProbeData::default(),
            inlays: Vec::new(),
            popups: Vec::new(),
            repeat_info: None,
            keymaps: Vec::new(),
            window_process_picks: Vec::new(),
            outputs: Vec::new(),
            pointer_window: None,
            pointer_surface: None,
            keyboard_surface: None,
            synced: false,
            pointer_copies: Vec::new(),
            input_method: Default::default(),
            tablet_probe: Default::default(),
            data_control: Default::default(),
            desktop_tools: Default::default(),
        };
        self.pump(&connection, &mut queue, &mut state);
        let bind = |name: &str, version: u32| -> u32 {
            let (global, advertised) = *state
                .globals
                .get(name)
                .unwrap_or_else(|| panic!("the session advertises no {name}"));
            assert!(
                advertised >= version,
                "{name} is older than version {version}"
            );
            global
        };
        let compositor = registry.bind(bind("wl_compositor", 4), 4, &handle, ());
        let shm = registry.bind(bind("wl_shm", 1), 1, &handle, ());
        let subcompositor = registry.bind(bind("wl_subcompositor", 1), 1, &handle, ());
        let shell = registry.bind(bind("xdg_wm_base", 1), 1, &handle, ());
        let decorations = registry.bind(bind("zxdg_decoration_manager_v1", 1), 1, &handle, ());
        let seat: wl_seat::WlSeat = registry.bind(bind("wl_seat", 5), 5, &handle, ());
        let widget_inspector = registry.bind(
            bind(
                "seeddesk_widget_inspector_manager_v1",
                WIDGET_INSPECTOR_PROTOCOL_VERSION,
            ),
            WIDGET_INSPECTOR_PROTOCOL_VERSION,
            &handle,
            (),
        );
        let activation = registry.bind(bind("xdg_activation_v1", 1), 1, &handle, ());
        let data_device_manager: wl_data_device_manager::WlDataDeviceManager =
            registry.bind(bind("wl_data_device_manager", 3), 3, &handle, ());
        let shell_inlays = registry.bind(bind("seeddesk_shell_v1", 1), 1, &handle, ());
        let window_menus =
            registry.bind(bind("seeddesk_window_menu_manager_v1", 1), 1, &handle, ());
        let press_triggers =
            registry.bind(bind("seeddesk_press_trigger_manager_v1", 1), 1, &handle, ());
        let host_cards = registry.bind(bind("seeddesk_host_card_manager_v1", 2), 2, &handle, ());
        let cursor_shapes = registry.bind(bind("wp_cursor_shape_manager_v1", 1), 1, &handle, ());
        let pointer_constraints =
            registry.bind(bind("zwp_pointer_constraints_v1", 1), 1, &handle, ());
        let relative_pointers: ZwpRelativePointerManagerV1 =
            registry.bind(bind("zwp_relative_pointer_manager_v1", 1), 1, &handle, ());
        let toplevel_drags = registry.bind(bind("xdg_toplevel_drag_manager_v1", 1), 1, &handle, ());
        let idle_inhibit = registry.bind(bind("zwp_idle_inhibit_manager_v1", 1), 1, &handle, ());
        let keyboard = seat.get_keyboard(&handle, ());
        let pointer = seat.get_pointer(&handle, ());
        let touch = seat.get_touch(&handle, ());
        let relative_pointer = relative_pointers.get_relative_pointer(&pointer, &handle, ());
        let data_device =
            create_data_device.then(|| data_device_manager.get_data_device(&seat, &handle, ()));
        let mut probe = Probe {
            connection,
            queue,
            state,
            compositor,
            shm,
            subcompositor,
            shell,
            decorations,
            seat,
            widget_inspector,
            activation,
            data_device,
            data_device_manager,
            shell_inlays,
            window_menus,
            press_triggers,
            host_cards,
            cursor_shapes,
            pointer_constraints,
            relative_pointers,
            toplevel_drags,
            _relative_pointer: relative_pointer,
            keyboard,
            pointer,
            _touch: touch,
            idle_inhibit,
            inhibitors: Vec::new(),
            locked: None,
            picks: Vec::new(),
            registry,
            connecting_process,
            pointer_copies: Vec::new(),
            _relative_pointer_copies: Vec::new(),
        };
        self.roundtrip(&mut probe);
        probe
    }

    /// Delivers everything the probe asked for and everything the session
    /// said back, deterministically: the probe's own sync comes back last.
    pub(super) fn roundtrip(&mut self, probe: &mut Probe) {
        let Probe {
            connection,
            queue,
            state,
            ..
        } = probe;
        self.pump(connection, queue, state);
        self.settle();
        self.pump(connection, queue, state);
    }

    /// Serves probe requests and delivers session events, presenting the displays' next frames in
    /// between, while leaving requests to the desktop generation unanswered.
    pub(super) fn roundtrip_without_the_generation(&mut self, probe: &mut Probe) {
        let Probe {
            connection,
            queue,
            state,
            ..
        } = probe;
        self.pump(connection, queue, state);
        self.present();
        self.pump(connection, queue, state);
    }

    fn pump(
        &mut self,
        connection: &Connection,
        queue: &mut EventQueue<ProbeState>,
        state: &mut ProbeState,
    ) {
        self.pump_result(connection, queue, state)
            .expect("the probe's requests were accepted");
    }

    pub(super) fn serve_without_the_generation(
        &mut self,
        probe: &mut Probe,
    ) -> std::result::Result<(), ::wayland_client::backend::protocol::ProtocolError> {
        let Probe {
            connection,
            queue,
            state,
            ..
        } = probe;
        self.pump_result(connection, queue, state)?;
        self.present();
        self.pump_result(connection, queue, state)
    }

    /// Delivers a client's pending requests and observes its fatal protocol
    /// refusal through the same pump ordinary round trips use.
    pub(super) fn protocol_refusal(
        &mut self,
        probe: &mut Probe,
    ) -> ::wayland_client::backend::protocol::ProtocolError {
        let Probe {
            connection,
            queue,
            state,
            ..
        } = probe;
        self.pump_result(connection, queue, state)
            .expect_err("a client protocol refusal")
    }

    fn pump_result(
        &mut self,
        connection: &Connection,
        queue: &mut EventQueue<ProbeState>,
        state: &mut ProbeState,
    ) -> std::result::Result<(), ::wayland_client::backend::protocol::ProtocolError> {
        state.synced = false;
        connection.display().sync(&queue.handle(), ());
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            if let Some(error) = connection.protocol_error() {
                return Err(error);
            }
            let _ = connection.flush();
            self.turn(Some(Duration::ZERO));
            if let Some(read) = queue.prepare_read() {
                let mut descriptor = libc::pollfd {
                    fd: read.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one live descriptor and a zero timeout.
                let ready = unsafe { libc::poll(&mut descriptor, 1, 0) } > 0;
                if ready {
                    match read.read() {
                        Ok(_) | Err(::wayland_client::backend::WaylandError::Protocol(_)) => {}
                        Err(error) => panic!("read what the session sent the probe: {error}"),
                    }
                }
            }
            if let Some(error) = connection.protocol_error() {
                return Err(error);
            }
            queue
                .dispatch_pending(state)
                .expect("dispatch the probe's events");
            if state.synced {
                return Ok(());
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung answering a probe\n{}",
                crate::clock::harness::watchdog_report()
            );
        }
    }
}

impl HeadlessSession {
    #[track_caller]
    pub(super) fn window_id(&self, title: &str) -> u64 {
        let found = self
            .runtime
            .wayland
            .windows
            .iter()
            .filter(|record| record.shell.alive() && record.shell.title() == title)
            .map(|record| record.id)
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{} windows are titled {title}", found.len());
        found[0]
    }

    /// Where `window`'s own content is on the desktop.
    #[track_caller]
    pub(super) fn client_rectangle(&self, window: u64) -> Rect {
        self.runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .expect("a live canonical window")
            .client_rectangle()
    }

    /// Whether `window`, or a dialog it owns, is the front-most window shown.
    pub(super) fn in_front(&self, window: u64) -> bool {
        self.runtime
            .wayland
            .windows
            .iter()
            .rev()
            .find(|record| record.mapped && record.presentation.shown)
            .is_some_and(|record| {
                record.id == window || record.origin_parent.flatten() == Some(window)
            })
    }

    /// The person brings `title` to the front with its button on the bar.
    #[track_caller]
    pub(super) fn raise(&mut self, title: &str) {
        let window = self.window_id(title);
        if self.in_front(window) {
            return;
        }
        // A probe's program is one nothing on the machine names, so its
        // button carries the window's own title; SeedDesk's own programs
        // are raised by a title that is their name.
        let label = format!("{title} window");
        let inventory = self.inventory();
        let button = inventory
            .one(&label, |node| {
                node.role == "window_button" && node.label == label
            })
            .1
            .clone();
        self.click(centre(&button));
        assert!(
            self.in_front(window),
            "its bar button did not raise {title}"
        );
    }
}

pub(super) fn middle(rectangle: Rect) -> crate::model::Point {
    crate::model::Point {
        x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    }
}

impl Probe {
    pub(super) fn create_data_device(&mut self, session: &mut HeadlessSession) {
        assert!(
            self.data_device.is_none(),
            "the client already has a data device"
        );
        self.data_device = Some(self.data_device_manager.get_data_device(
            &self.seat,
            &self.handle(),
            (),
        ));
        session.roundtrip(self);
    }

    pub(super) fn data_device_id(&self) -> u32 {
        self.data_device().id().protocol_id()
    }

    fn data_device(&self) -> &wl_data_device::WlDataDevice {
        self.data_device
            .as_ref()
            .expect("this client has created its data device")
    }

    pub(super) fn handle(&self) -> QueueHandle<ProbeState> {
        self.queue.handle()
    }

    pub(super) fn advertises(&self, interface: &str) -> bool {
        self.state.globals.contains_key(interface)
    }

    /// Reads a fresh registry advertisement after the broker's authority changes,
    /// without asking a stopped desktop generation to settle its own work.
    pub(super) fn refresh_globals_without_the_generation(&mut self, session: &mut HeadlessSession) {
        self.state.globals.clear();
        self.registry = self.connection.display().get_registry(&self.handle(), ());
        session.roundtrip_without_the_generation(self);
    }

    pub(super) fn bind_global<I>(&self, interface: &str, version: u32) -> I
    where
        I: Proxy + 'static,
        ProbeState: Dispatch<I, ()>,
    {
        let (global, advertised) = *self
            .state
            .globals
            .get(interface)
            .unwrap_or_else(|| panic!("the session advertises no {interface}"));
        assert!(
            advertised >= version,
            "{interface} is older than version {version}"
        );
        self.registry.bind(global, version, &self.handle(), ())
    }

    pub(super) fn seat(&self) -> &wl_seat::WlSeat {
        &self.seat
    }

    pub(super) fn wl_compositor(&self) -> &wl_compositor::WlCompositor {
        &self.compositor
    }

    pub(super) fn wl_shm(&self) -> &wl_shm::WlShm {
        &self.shm
    }

    /// The pointer-constraints global and this probe's pointer, for a
    /// scenario that asks for a hold of its own.
    pub(super) fn pointer_constraints(&self) -> (&ZwpPointerConstraintsV1, &wl_pointer::WlPointer) {
        (&self.pointer_constraints, &self.pointer)
    }

    /// A surface belonging to no window, for a role a scenario gives it.
    pub(super) fn create_surface(&self) -> wl_surface::WlSurface {
        self.compositor.create_surface(&self.handle(), usize::MAX)
    }

    pub(super) fn window_surface(&self, window: usize) -> wl_surface::WlSurface {
        self.state.windows[window].surface.clone()
    }

    pub(super) fn observe_fractional_scale(
        &self,
        surface: &wl_surface::WlSurface,
    ) -> WpFractionalScaleV1 {
        let manager: WpFractionalScaleManagerV1 =
            self.bind_global("wp_fractional_scale_manager_v1", 1);
        let scale =
            manager.get_fractional_scale(surface, &self.handle(), surface.id().protocol_id());
        manager.destroy();
        scale
    }

    pub(super) fn subsurface(
        &self,
        child: &wl_surface::WlSurface,
        parent: &wl_surface::WlSurface,
    ) -> wl_subsurface::WlSubsurface {
        self.subcompositor
            .get_subsurface(child, parent, &self.handle(), ())
    }

    pub(super) fn inhibit_surface(
        &mut self,
        session: &mut HeadlessSession,
        surface: &wl_surface::WlSurface,
    ) -> usize {
        let inhibitor = self
            .idle_inhibit
            .create_inhibitor(surface, &self.handle(), ());
        self.inhibitors.push(Some(inhibitor));
        session.roundtrip(self);
        self.inhibitors.len() - 1
    }

    #[track_caller]
    pub(super) fn paint_whole_surface(
        &self,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
        pixels: &[u8],
    ) {
        self.paint_surface(
            surface,
            size,
            pixels,
            &[Rect {
                x: 0,
                y: 0,
                width: size.0,
                height: size.1,
            }],
        );
    }

    fn ensure_widget_provider(&mut self, window: usize) {
        let handle = self.handle();
        let provider = self.state.widgets.entry(window).or_default();
        if provider.inspector.is_none() {
            provider.inspector = Some(self.widget_inspector.inspect_surface(
                &self.state.windows[window].surface,
                &handle,
                window,
            ));
        }
    }

    pub(super) fn observe_pointer_assistance(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) -> Option<u32> {
        self.ensure_widget_provider(window);
        session.roundtrip(self);
        self.state.widgets[&window].pointer_observation
    }
    pub(super) fn pointer_assistance_actions(&self, window: usize) -> &[ProbeAssistedPointer] {
        &self.state.widgets[&window].pointer_actions
    }
    pub(super) fn publish_pointer_target(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        observation: u32,
        target: &crate::desktop_protocol::PointerTarget,
    ) {
        let proxy = self.state.widgets[&window].inspector.as_ref().unwrap();
        let area = target.rectangle;
        proxy.pointer_target(
            observation,
            (target.revision >> 32) as u32,
            target.revision as u32,
            target.identity.clone(),
            target.operations,
            target.control as u32,
            area.x,
            area.y,
            area.width,
            area.height,
        );
        session.roundtrip(self);
    }
    pub(super) fn answer_pointer_assistance(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        request: u32,
        accepted: bool,
    ) {
        self.state.widgets[&window]
            .inspector
            .as_ref()
            .unwrap()
            .assist_pointer_result(request, u32::from(accepted));
        session.roundtrip(self);
    }

    /// Register a compact focus provider without collecting any inventory.
    pub(super) fn observe_geometry(&mut self, session: &mut HeadlessSession, window: usize) -> u32 {
        self.ensure_widget_provider(window);
        session.roundtrip(self);
        self.state.widgets[&window]
            .geometry_observation
            .expect("the focused provider is observed")
    }

    pub(super) fn publish_geometry(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        observation: u32,
        revision: u64,
        geometry: seeddesk_ui::accessibility::geometry::FocusGeometry,
    ) {
        let provider = self.state.widgets[&window].inspector.as_ref().unwrap();
        let area = geometry.rectangle.unwrap_or_default();
        provider.target_geometry(
            observation,
            (revision >> 32) as u32,
            revision as u32,
            geometry.target,
            if geometry.rectangle.is_some() {
                1
            } else if geometry.offscreen {
                2
            } else {
                0
            },
            area.x,
            area.y,
            area.width,
            area.height,
        );
        session.roundtrip(self);
    }

    /// Publish this surface-local hierarchy as the program's answer to a hit
    /// test. The broker still validates, authenticates and translates it.
    pub(super) fn offer_widget_inspection(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        payload: WidgetInspectionPayload,
    ) {
        self.ensure_widget_provider(window);
        self.state.widgets.get_mut(&window).unwrap().inspection = Some(payload);
        session.roundtrip(self);
    }

    pub(super) fn offer_app_calls(&mut self, session: &mut HeadlessSession, window: usize) {
        self.ensure_widget_provider(window);
        session.roundtrip(self);
    }

    pub(super) fn press_is_own(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
    ) -> bool {
        self.ensure_widget_provider(window);
        self.state.widgets[&window]
            .inspector
            .as_ref()
            .expect("the window has a provider")
            .check_press(serial);
        session.roundtrip(self);
        let answers = std::mem::take(
            &mut self
                .state
                .widgets
                .get_mut(&window)
                .expect("the window has a provider")
                .press_origins,
        );
        let [(answered, own)] = answers[..] else {
            panic!("one press asked about is answered once: {answers:?}");
        };
        assert_eq!(answered, serial);
        own == 1
    }

    pub(super) fn app_calls(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) -> Vec<(u32, String)> {
        session.roundtrip(self);
        self.state
            .widgets
            .get(&window)
            .map_or_else(Vec::new, |widgets| widgets.calls.clone())
    }

    /// Files passed to this window's app calls since last asked.
    pub(super) fn app_call_files(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) -> Vec<ProbeCallFile> {
        session.roundtrip(self);
        self.state
            .widgets
            .get_mut(&window)
            .map_or_else(Vec::new, |widgets| std::mem::take(&mut widgets.call_files))
    }

    pub(super) fn answer_app_call(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        query: u32,
        payload: &str,
        picture: Option<(std::os::fd::OwnedFd, u32)>,
    ) {
        let proxy = self.state.widgets[&window].inspector.clone().unwrap();
        if let Some((picture, size)) = picture {
            use std::os::fd::AsFd;
            proxy.call_picture(query, picture.as_fd(), size);
        }
        send_chunked_payload(
            payload,
            |part| proxy.call_result_chunk(query, part),
            |last| proxy.call_result(query, last),
        );
        session.roundtrip(self);
    }

    pub(super) fn app_call_unavailable(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        query: u32,
    ) {
        self.state.widgets[&window]
            .inspector
            .as_ref()
            .unwrap()
            .call_unavailable(query);
        session.roundtrip(self);
    }

    pub(super) fn withdraw_widget_provider(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) {
        if let Some(inspector) = self
            .state
            .widgets
            .get_mut(&window)
            .and_then(|widgets| widgets.inspector.take())
        {
            inspector.destroy();
        }
        session.roundtrip(self);
    }

    pub(super) fn offer_widget_inventory(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        payload: WidgetInventoryPayload,
    ) {
        self.ensure_widget_provider(window);
        self.state.widgets.get_mut(&window).unwrap().inventory = Some(payload);
        session.roundtrip(self);
    }

    pub(super) fn pick_widget(&mut self, session: &mut HeadlessSession) -> usize {
        let index = self.state.widget_picks.len();
        let proxy = self.widget_inspector.pick(&self.handle(), index);
        self.state.widget_picks.push(ProbeWidgetPick {
            proxy,
            parts: String::new(),
            chunks: 0,
            answer: None,
        });
        session.roundtrip(self);
        index
    }

    pub(super) fn destroy_widget_pick(&mut self, session: &mut HeadlessSession, pick: usize) {
        self.state.widget_picks[pick].proxy.destroy();
        session.roundtrip(self);
    }

    pub(super) fn create_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (i32, i32),
        parent: Option<usize>,
    ) -> usize {
        let index = self.create_unmapped_window(session, title, size, parent);
        self.draw(session, index);
        index
    }

    pub(super) fn create_unmapped_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (i32, i32),
        parent: Option<usize>,
    ) -> usize {
        self.create_unmapped_window_drawn_by(
            session,
            title,
            size,
            parent,
            ProbeDecorations::Desktop,
        )
    }

    /// Maps a toplevel with no app_id; the desktop withholds keyboard focus until the user
    /// navigates to it.
    pub(super) fn create_window_saying_nothing(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (i32, i32),
    ) -> usize {
        let index = self.create_unmapped_window_named(
            session,
            title,
            None,
            size,
            None,
            ProbeDecorations::Desktop,
        );
        self.draw(session, index);
        index
    }

    pub(super) fn create_window_drawn_by(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (i32, i32),
        decorations: ProbeDecorations,
    ) -> usize {
        let index = self.create_unmapped_window_drawn_by(session, title, size, None, decorations);
        self.draw(session, index);
        index
    }

    pub(super) fn create_window_of(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        app_id: &str,
        size: (i32, i32),
    ) -> usize {
        let index = self.create_unmapped_window(session, title, size, None);
        self.state.windows[index]
            .toplevel
            .set_app_id(format!("org.seeddesk.{app_id}"));
        self.draw(session, index);
        index
    }

    pub(super) fn create_window_declaring(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        app_id: &str,
        size: (i32, i32),
    ) -> usize {
        let index = self.create_unmapped_window_named(
            session,
            title,
            Some(app_id),
            size,
            None,
            ProbeDecorations::Desktop,
        );
        self.draw(session, index);
        index
    }

    pub(super) fn create_fixed_picture_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        app_id: &str,
        size: (i32, i32),
        picture: (i32, i32),
    ) -> usize {
        let index = self.create_unmapped_window_named(
            session,
            title,
            Some(app_id),
            size,
            None,
            ProbeDecorations::Program,
        );
        let toplevel = &self.state.windows[index].toplevel;
        toplevel.set_min_size(picture.0, picture.1);
        toplevel.set_max_size(picture.0, picture.1);
        self.draw(session, index);
        index
    }

    fn create_unmapped_window_drawn_by(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (i32, i32),
        parent: Option<usize>,
        decorations: ProbeDecorations,
    ) -> usize {
        // Synthesize a per-title app_id so each window gets its own bar entry named after the
        // title.
        let app_id = format!(
            "org.seeddesk.{}",
            title.split_whitespace().collect::<String>()
        );
        self.create_unmapped_window_named(session, title, Some(&app_id), size, parent, decorations)
    }

    fn create_unmapped_window_named(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        app_id: Option<&str>,
        size: (i32, i32),
        parent: Option<usize>,
        decorations: ProbeDecorations,
    ) -> usize {
        self.create_unmapped_window_with_requests(
            session,
            (title, app_id),
            size,
            parent,
            decorations,
            &[],
        )
    }

    /// Sends the requested states before the initial bufferless commit, as a
    /// toolkit presenting an initially maximized/fullscreen toplevel does.
    pub(super) fn create_window_with_initial_requests(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        requests: &[WindowStateRequest],
    ) -> usize {
        let index = self.create_unmapped_window_with_requests(
            session,
            (title, Some("org.seeddesk.InitialStateProbe")),
            (400, 300),
            None,
            ProbeDecorations::Program,
            requests,
        );
        self.draw(session, index);
        index
    }

    fn create_unmapped_window_with_requests(
        &mut self,
        session: &mut HeadlessSession,
        identity: (&str, Option<&str>),
        size: (i32, i32),
        parent: Option<usize>,
        decorations: ProbeDecorations,
        requests: &[WindowStateRequest],
    ) -> usize {
        let (title, app_id) = identity;
        let handle = self.handle();
        let index = self.state.windows.len();
        let surface = self.compositor.create_surface(&handle, index);
        let xdg = self.shell.get_xdg_surface(&surface, &handle, index);
        let toplevel = xdg.get_toplevel(&handle, index);
        toplevel.set_title(title.to_owned());
        if let Some(app_id) = app_id {
            toplevel.set_app_id(app_id.to_owned());
        }
        if let Some(parent) = parent {
            toplevel.set_parent(Some(&self.state.windows[parent].toplevel));
        }
        let decoration = self
            .decorations
            .get_toplevel_decoration(&toplevel, &handle, ());
        decoration.set_mode(match decorations {
            ProbeDecorations::Desktop => zxdg_toplevel_decoration_v1::Mode::ServerSide,
            ProbeDecorations::Program => zxdg_toplevel_decoration_v1::Mode::ClientSide,
        });
        for request in requests {
            match request {
                WindowStateRequest::Maximize => toplevel.set_maximized(),
                WindowStateRequest::Unmaximize => toplevel.unset_maximized(),
                WindowStateRequest::Fullscreen => toplevel.set_fullscreen(None),
                WindowStateRequest::Unfullscreen => toplevel.unset_fullscreen(),
                WindowStateRequest::Minimize => toplevel.set_minimized(),
            }
        }
        surface.commit();
        self.state.windows.push(ProbeWindow {
            surface,
            _xdg: xdg,
            toplevel,
            size,
            configured: false,
            closed: false,
            close_requested: false,
            close_requests: 0,
            configures: Vec::new(),
            pending: ProbeConfigure::default(),
            frames_done: 0,
            outputs: BTreeSet::new(),
        });
        session.roundtrip(self);
        assert!(
            self.state.windows[index].configured,
            "the session never configured {title}"
        );
        index
    }

    /// Queues open+close toplevel requests for the next round trip without drawing or tracking
    /// objects in probe state.
    pub(super) fn open_and_close_toplevel(&mut self) {
        let handle = self.handle();
        let surface = self.compositor.create_surface(&handle, usize::MAX);
        let xdg = self.shell.get_xdg_surface(&surface, &handle, usize::MAX);
        let toplevel = xdg.get_toplevel(&handle, usize::MAX);
        toplevel.destroy();
        xdg.destroy();
        surface.destroy();
    }

    /// Returns the window menu proxy without roundtripping so tests can distinguish staged entries
    /// from committed declarations.
    pub(super) fn window_menu(&self, window: usize) -> ClientWindowMenu {
        self.window_menus.get_window_menu(
            &self.state.windows[window].surface,
            &self.handle(),
            window,
        )
    }

    pub(super) fn press_trigger(&self, window: usize) -> ClientPressTrigger {
        self.press_triggers.get_press_trigger(
            &self.state.windows[window].surface,
            &self.handle(),
            window,
        )
    }

    /// Obtain the card marker of a window's surface; it applies with the
    /// surface's next commit.
    pub(super) fn host_card(&self, window: usize) -> ClientHostCard {
        self.host_cards
            .get_host_card(&self.state.windows[window].surface, &self.handle(), ())
    }

    pub(super) fn set_sensitive_input(&self, window: usize, shown: bool) {
        self.host_cards
            .set_sensitive_input(&self.state.windows[window].surface, u32::from(shown));
    }

    pub(super) fn draw(&mut self, session: &mut HeadlessSession, window: usize) {
        self.commit_fresh_buffer(window);
        session.roundtrip(self);
    }

    pub(super) fn draw_without_the_generation(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) {
        self.commit_fresh_buffer(window);
        session.roundtrip_without_the_generation(self);
    }

    pub(super) fn draw_frame_without_the_generation(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
    ) {
        let handle = self.handle();
        let surface = self.state.windows[window].surface.clone();
        surface.frame(&handle, FrameOf(window));
        self.draw_without_the_generation(session, window);
    }

    #[track_caller]
    fn commit_fresh_buffer(&mut self, window: usize) {
        let size = self.state.windows[window].size;
        let surface = self.state.windows[window].surface.clone();
        self.commit_blank_surface(&surface, size);
    }

    #[track_caller]
    fn commit_blank_surface(&self, surface: &wl_surface::WlSurface, (width, height): (i32, i32)) {
        let (buffer, _file) =
            self.create_shm_buffer((width, height), wl_shm::Format::Argb8888, None);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
    }

    pub(super) fn buffer_size(&self, window: usize) -> (i32, i32) {
        self.state.windows[window].size
    }

    #[track_caller]
    pub(super) fn draw_rgba(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        pixels: &[u8],
    ) {
        let (width, height) = self.buffer_size(window);
        self.draw_rgba_damage(
            session,
            window,
            pixels,
            &[Rect {
                x: 0,
                y: 0,
                width,
                height,
            }],
        );
    }

    #[track_caller]
    pub(super) fn draw_solid(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        color: [u8; 4],
    ) {
        let (width, height) = self.buffer_size(window);
        let pixels = color.repeat((width * height) as usize);
        self.draw_rgba(session, window, &pixels);
    }

    /// Commits RGBA pixels with explicit damage; caller must keep undamaged pixels identical to the
    /// previous frame, as Wayland requires.
    #[track_caller]
    pub(super) fn draw_rgba_damage(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        pixels: &[u8],
        damage: &[Rect],
    ) {
        let surface = self.state.windows[window].surface.clone();
        self.paint_surface(&surface, self.buffer_size(window), pixels, damage);
        session.roundtrip(self);
    }

    #[track_caller]
    pub(super) fn draw_popup_rgba(
        &mut self,
        session: &mut HeadlessSession,
        popup: usize,
        pixels: &[u8],
    ) {
        let popup = &self.state.popups[popup];
        self.paint_whole_surface(&popup.surface, popup.size, pixels);
        session.roundtrip(self);
    }

    #[track_caller]
    fn paint_surface(
        &self,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
        pixels: &[u8],
        damage: &[Rect],
    ) {
        self.attach_surface(surface, size, pixels, damage);
        surface.commit();
    }

    #[track_caller]
    fn create_shm_buffer(
        &self,
        (width, height): (i32, i32),
        format: wl_shm::Format,
        pixels: Option<&[u8]>,
    ) -> (wl_buffer::WlBuffer, std::fs::File) {
        let handle = self.handle();
        let stride = width * 4;
        let length = stride * height;
        let mut file = tempfile::tempfile().expect("a probe buffer");
        if let Some(pixels) = pixels {
            assert_eq!(pixels.len(), length as usize);
            let bytes = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| {
                    u32::from_be_bytes([pixel[3], pixel[0], pixel[1], pixel[2]]).to_ne_bytes()
                })
                .collect::<Vec<_>>();
            file.write_all(&bytes).expect("write actual probe pixels");
        } else {
            file.set_len(u64::try_from(length).expect("a positive buffer size"))
                .expect("size a probe buffer");
        }
        let pool = self.shm.create_pool(file.as_fd(), length, &handle, ());
        let buffer = pool.create_buffer(0, width, height, stride, format, &handle, ());
        pool.destroy();
        (buffer, file)
    }

    #[track_caller]
    pub(super) fn blank_buffer(
        &self,
        size: (i32, i32),
        format: wl_shm::Format,
    ) -> (wl_buffer::WlBuffer, std::fs::File) {
        self.create_shm_buffer(size, format, None)
    }

    #[track_caller]
    pub(super) fn attach_whole_surface(
        &self,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
        pixels: &[u8],
    ) {
        self.attach_surface(
            surface,
            size,
            pixels,
            &[Rect {
                x: 0,
                y: 0,
                width: size.0,
                height: size.1,
            }],
        );
    }

    pub(super) fn frame_on_surface(&self, surface: &wl_surface::WlSurface, window: usize) {
        surface.frame(&self.handle(), FrameOf(window));
    }

    #[track_caller]
    fn attach_surface(
        &self,
        surface: &wl_surface::WlSurface,
        (width, height): (i32, i32),
        pixels: &[u8],
        damage: &[Rect],
    ) {
        let (buffer, _file) =
            self.create_shm_buffer((width, height), wl_shm::Format::Argb8888, Some(pixels));
        surface.attach(Some(&buffer), 0, 0);
        for rectangle in damage {
            assert!(
                rectangle.x >= 0
                    && rectangle.y >= 0
                    && rectangle.right() <= width
                    && rectangle.bottom() <= height
            );
            surface.damage_buffer(rectangle.x, rectangle.y, rectangle.width, rectangle.height);
        }
    }

    pub(super) fn request_frame(&mut self, session: &mut HeadlessSession, window: usize) {
        let surface = &self.state.windows[window].surface;
        surface.frame(&self.handle(), FrameOf(window));
        surface.commit();
        session.roundtrip(self);
    }

    pub(super) fn maximize(&mut self, session: &mut HeadlessSession, window: usize) {
        self.state.windows[window].toplevel.set_maximized();
        session.roundtrip(self);
    }

    pub(super) fn unmaximize(&mut self, session: &mut HeadlessSession, window: usize) {
        self.state.windows[window].toplevel.unset_maximized();
        session.roundtrip(self);
    }

    pub(super) fn minimize(&mut self, session: &mut HeadlessSession, window: usize) {
        self.state.windows[window].toplevel.set_minimized();
        session.roundtrip(self);
    }

    pub(super) fn begin_move(&mut self, session: &mut HeadlessSession, window: usize, serial: u32) {
        self.state.windows[window]
            .toplevel
            ._move(&self.seat, serial);
        session.roundtrip(self);
    }

    pub(super) fn name_cursor(&mut self, session: &mut HeadlessSession, shape: ProbeCursorShape) {
        let serial = self
            .state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::PointerEnter { serial, .. } => Some(*serial),
                _ => None,
            })
            .expect("the pointer never arrived on this program");
        let handle = self.handle();
        let device = self.cursor_shapes.get_pointer(&self.pointer, &handle, ());
        device.set_shape(serial, shape);
        session.roundtrip(self);
    }

    pub(super) fn lock_pointer(&mut self, session: &mut HeadlessSession, window: usize) {
        let handle = self.handle();
        let locked = self.pointer_constraints.lock_pointer(
            &self.state.windows[window].surface,
            &self.pointer,
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &handle,
            (),
        );
        self.state.windows[window].surface.commit();
        self.locked = Some(locked);
        session.roundtrip(self);
    }

    pub(super) fn hint_cursor(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        at: (f64, f64),
    ) {
        self.locked
            .as_ref()
            .expect("the program holds no pointer lock")
            .set_cursor_position_hint(at.0, at.1);
        self.state.windows[window].surface.commit();
        session.roundtrip(self);
    }

    /// Starts a window-carrying drag with a private MIME type, attaching an unmapped window grabbed
    /// at grab.
    pub(super) fn start_window_carrying_drag(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        carried: usize,
        grab: (i32, i32),
    ) {
        self.start_window_carrying_drag_payload(session, window, serial, carried, grab, &[]);
    }

    pub(super) fn start_window_carrying_drag_payload(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        carried: usize,
        grab: (i32, i32),
        payload: &[u8],
    ) -> wl_data_source::WlDataSource {
        let handle = self.handle();
        let source = self.data_device_manager.create_data_source(&handle, ());
        source.offer("application/x-seeddesk-headless-tab".to_owned());
        source.set_actions(wl_data_device_manager::DndAction::Move);
        self.state
            .data
            .sources
            .push((source.clone(), payload.to_vec()));
        let drag = self
            .toplevel_drags
            .get_xdg_toplevel_drag(&source, &handle, ());
        self.data_device().start_drag(
            Some(&source),
            &self.state.windows[window].surface,
            None,
            serial,
        );
        drag.attach(&self.state.windows[carried].toplevel, grab.0, grab.1);
        self.state.windows[carried].surface.commit();
        session.roundtrip(self);
        self.draw(session, carried);
        source
    }

    pub(super) fn set_fullscreen(&mut self, session: &mut HeadlessSession, window: usize) {
        self.state.windows[window].toplevel.set_fullscreen(None);
        session.roundtrip(self);
    }

    pub(super) fn unset_fullscreen(&mut self, session: &mut HeadlessSession, window: usize) {
        self.state.windows[window].toplevel.unset_fullscreen();
        session.roundtrip(self);
    }

    /// Draws one frame of window and requests wl_surface.frame; does not auto-redraw until called
    /// again.
    pub(super) fn draw_frame(&mut self, session: &mut HeadlessSession, window: usize) {
        let handle = self.handle();
        let surface = self.state.windows[window].surface.clone();
        surface.frame(&handle, FrameOf(window));
        self.draw(session, window);
    }

    pub(super) fn enter_serial(&self, window: usize) -> Option<u32> {
        let mut entered = None;
        for event in &self.state.events {
            match event {
                ProbeEvent::PointerEnter { window: on, serial } if *on == window => {
                    entered = Some(*serial);
                }
                _ => {}
            }
        }
        entered
    }

    pub(super) fn hide_cursor(&mut self, session: &mut HeadlessSession, serial: u32) {
        self.pointer.set_cursor(serial, None, 0, 0);
        session.roundtrip(self);
    }

    pub(super) fn set_cursor_shape(
        &mut self,
        session: &mut HeadlessSession,
        serial: u32,
        shape: ProbeCursorShape,
    ) {
        let handle = self.handle();
        let device = self.cursor_shapes.get_pointer(&self.pointer, &handle, ());
        device.set_shape(serial, shape);
        session.roundtrip(self);
    }

    pub(super) fn inhibit_idle(&mut self, session: &mut HeadlessSession, window: usize) -> usize {
        let handle = self.handle();
        let inhibitor =
            self.idle_inhibit
                .create_inhibitor(&self.state.windows[window].surface, &handle, ());
        self.inhibitors.push(Some(inhibitor));
        session.roundtrip(self);
        self.inhibitors.len() - 1
    }

    pub(super) fn release_idle_inhibitor(
        &mut self,
        session: &mut HeadlessSession,
        inhibitor: usize,
    ) {
        self.inhibitors[inhibitor]
            .take()
            .expect("the inhibitor is still standing")
            .destroy();
        session.roundtrip(self);
    }

    /// Create an xdg surface without a role, commit or buffer, for raw
    /// constructor validation rather than a configured/mapped popup.
    pub(super) fn raw_xdg_surface(&self) -> (wl_surface::WlSurface, xdg_surface::XdgSurface) {
        let surface = self.create_surface();
        let xdg = self
            .shell
            .get_xdg_surface(&surface, &self.handle(), PopupSurface(usize::MAX));
        (surface, xdg)
    }

    pub(super) fn raw_popup(
        &self,
        surface: &xdg_surface::XdgSurface,
        parent: Option<&xdg_surface::XdgSurface>,
    ) -> xdg_popup::XdgPopup {
        let positioner = self.shell.create_positioner(&self.handle(), ());
        positioner.set_size(1, 1);
        positioner.set_anchor_rect(0, 0, 1, 1);
        let popup = surface.get_popup(parent, &positioner, &self.handle(), usize::MAX);
        positioner.destroy();
        popup
    }

    /// Creates a popup below anchor with slide/flip constraint adjustment enabled, returning once
    /// configured.
    pub(super) fn create_popup(
        &mut self,
        session: &mut HeadlessSession,
        parent: usize,
        anchor: Rect,
        size: (i32, i32),
    ) -> usize {
        self.create_popup_on(session, ProbeSurface::Window(parent), anchor, size, None)
    }

    /// Opens a popup over a toplevel or another popup. An explicit grab uses
    /// the client's actual input serial and is sent before the initial commit,
    /// exactly as xdg-shell requires. Mapping/configure alone never grants it.
    pub(super) fn create_popup_on(
        &mut self,
        session: &mut HeadlessSession,
        parent: ProbeSurface,
        anchor: Rect,
        size: (i32, i32),
        grab_serial: Option<u32>,
    ) -> usize {
        let handle = self.handle();
        let index = self.state.popups.len();
        let positioner = self.shell.create_positioner(&handle, ());
        positioner.set_size(size.0, size.1);
        positioner.set_anchor_rect(anchor.x, anchor.y, anchor.width, anchor.height);
        positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        positioner.set_constraint_adjustment(
            xdg_positioner::ConstraintAdjustment::SlideX
                | xdg_positioner::ConstraintAdjustment::SlideY
                | xdg_positioner::ConstraintAdjustment::FlipX
                | xdg_positioner::ConstraintAdjustment::FlipY,
        );
        let surface = self.compositor.create_surface(&handle, usize::MAX);
        let xdg = self
            .shell
            .get_xdg_surface(&surface, &handle, PopupSurface(index));
        let parent_xdg = match parent {
            ProbeSurface::Window(window) => self.state.windows[window]._xdg.clone(),
            ProbeSurface::Popup(popup) => self.state.popups[popup]._xdg.clone(),
        };
        let popup = xdg.get_popup(Some(&parent_xdg), &positioner, &handle, index);
        if let Some(serial) = grab_serial {
            popup.grab(&self.seat, serial);
        }
        positioner.destroy();
        surface.commit();
        self.state.popups.push(ProbePopup {
            surface,
            _xdg: xdg,
            popup,
            size,
            placed: None,
            configured: false,
            dismissed: false,
        });
        session.roundtrip(self);
        assert!(
            self.state.popups[index].configured,
            "the session never placed the popup"
        );
        let size = self.state.popups[index].size;
        let surface = self.state.popups[index].surface.clone();
        self.commit_blank_surface(&surface, size);
        session.roundtrip(self);
        index
    }

    /// Opens a popup with explicit positioner constraint adjustments (for
    /// example slide + resize to fit over the whole display, or none to place
    /// at exact anchor coordinates).
    pub(super) fn create_popup_with_adjustment(
        &mut self,
        session: &mut HeadlessSession,
        parent: usize,
        anchor: Rect,
        size: (i32, i32),
        adjustment: xdg_positioner::ConstraintAdjustment,
    ) -> usize {
        let handle = self.handle();
        let index = self.state.popups.len();
        let positioner = self.shell.create_positioner(&handle, ());
        positioner.set_size(size.0, size.1);
        positioner.set_anchor_rect(anchor.x, anchor.y, anchor.width, anchor.height);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        positioner.set_constraint_adjustment(adjustment);
        let surface = self.compositor.create_surface(&handle, usize::MAX);
        let xdg = self
            .shell
            .get_xdg_surface(&surface, &handle, PopupSurface(index));
        let parent_xdg = self.state.windows[parent]._xdg.clone();
        let popup = xdg.get_popup(Some(&parent_xdg), &positioner, &handle, index);
        positioner.destroy();
        surface.commit();
        self.state.popups.push(ProbePopup {
            surface,
            _xdg: xdg,
            popup,
            size,
            placed: None,
            configured: false,
            dismissed: false,
        });
        session.roundtrip(self);
        assert!(
            self.state.popups[index].configured,
            "the session never placed the popup"
        );
        index
    }

    /// Opens `depth` popups, each nested in the one before and the first on
    /// `parent`, without committing any of them; returns them in order from
    /// the outermost. The desktop answers them as it answers any popup.
    pub(super) fn open_popup_chain(
        &mut self,
        session: &mut HeadlessSession,
        parent: ProbeSurface,
        depth: usize,
    ) -> Vec<usize> {
        let handle = self.handle();
        let positioner = self.shell.create_positioner(&handle, ());
        positioner.set_size(10, 10);
        positioner.set_anchor_rect(0, 0, 1, 1);
        let mut parent_xdg = match parent {
            ProbeSurface::Window(window) => self.state.windows[window]._xdg.clone(),
            ProbeSurface::Popup(popup) => self.state.popups[popup]._xdg.clone(),
        };
        let mut chain = Vec::with_capacity(depth);
        for _ in 0..depth {
            let index = self.state.popups.len();
            let surface = self.compositor.create_surface(&handle, usize::MAX);
            let xdg = self
                .shell
                .get_xdg_surface(&surface, &handle, PopupSurface(index));
            let popup = xdg.get_popup(Some(&parent_xdg), &positioner, &handle, index);
            parent_xdg = xdg.clone();
            self.state.popups.push(ProbePopup {
                surface,
                _xdg: xdg,
                popup,
                size: (10, 10),
                placed: None,
                configured: false,
                dismissed: false,
            });
            chain.push(index);
        }
        positioner.destroy();
        session.roundtrip(self);
        chain
    }

    /// Opens count sibling popups on parent in one batch and round trip (popups queue nothing
    /// desktop-side, so any count is safe).
    pub(super) fn open_sibling_popups(
        &mut self,
        session: &mut HeadlessSession,
        parent: ProbeSurface,
        count: usize,
    ) -> Vec<usize> {
        let handle = self.handle();
        let positioner = self.shell.create_positioner(&handle, ());
        positioner.set_size(10, 10);
        positioner.set_anchor_rect(0, 0, 1, 1);
        let parent_xdg = match parent {
            ProbeSurface::Window(window) => self.state.windows[window]._xdg.clone(),
            ProbeSurface::Popup(popup) => self.state.popups[popup]._xdg.clone(),
        };
        let mut popups = Vec::with_capacity(count);
        for _ in 0..count {
            let index = self.state.popups.len();
            let surface = self.compositor.create_surface(&handle, usize::MAX);
            let xdg = self
                .shell
                .get_xdg_surface(&surface, &handle, PopupSurface(index));
            let popup = xdg.get_popup(Some(&parent_xdg), &positioner, &handle, index);
            self.state.popups.push(ProbePopup {
                surface,
                _xdg: xdg,
                popup,
                size: (10, 10),
                placed: None,
                configured: false,
                dismissed: false,
            });
            popups.push(index);
        }
        positioner.destroy();
        session.roundtrip(self);
        popups
    }

    /// Queues a toplevel request for the next round trip without waiting for configure or tracking
    /// it in probe state (for refusal tests).
    pub(super) fn request_toplevel(&mut self) {
        let handle = self.handle();
        let surface = self.compositor.create_surface(&handle, usize::MAX);
        let xdg = self.shell.get_xdg_surface(&surface, &handle, usize::MAX);
        let _toplevel = xdg.get_toplevel(&handle, usize::MAX);
        surface.commit();
    }

    pub(super) fn grab_popup(&mut self, session: &mut HeadlessSession, popup: usize, serial: u32) {
        self.state.popups[popup].popup.grab(&self.seat, serial);
        session.roundtrip(self);
    }

    pub(super) fn close_popup(&mut self, session: &mut HeadlessSession, popup: usize) {
        let closing = &self.state.popups[popup];
        closing.popup.destroy();
        closing._xdg.destroy();
        closing.surface.destroy();
        session.roundtrip(self);
    }

    pub(super) fn modifiers(&self) -> Option<(u32, u32, u32, u32)> {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                } => Some((*depressed, *latched, *locked, *group)),
                _ => None,
            })
    }

    pub(super) fn output_names(&self) -> Vec<String> {
        self.state
            .outputs
            .iter()
            .filter_map(|output| output.name.clone())
            .collect()
    }

    pub(super) fn window_outputs(&self, window: usize) -> BTreeSet<String> {
        self.state.windows[window].outputs.clone()
    }

    pub(super) fn configure(&self, window: usize) -> ProbeConfigure {
        *self.state.windows[window]
            .configures
            .last()
            .expect("the window was configured")
    }

    pub(super) fn pointer_at(&self, window: usize) -> Option<(f64, f64)> {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::PointerAt { window: at, x, y } if *at == window => Some((*x, *y)),
                _ => None,
            })
    }

    pub(super) fn reply_to_ping(&self, serial: u32) {
        self.shell.pong(serial);
    }

    pub(super) fn close_window(&mut self, session: &mut HeadlessSession, window: usize) {
        let closing = &mut self.state.windows[window];
        closing.closed = true;
        closing.toplevel.destroy();
        closing._xdg.destroy();
        closing.surface.destroy();
        session.roundtrip(self);
    }

    pub(super) fn activation_token(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
    ) -> String {
        self.request_activation_token(session, window, serial, None)
    }

    pub(super) fn activation_token_for(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        app_id: &str,
    ) -> String {
        self.request_activation_token(session, window, serial, Some(app_id))
    }

    fn request_activation_token(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        app_id: Option<&str>,
    ) -> String {
        let handle = self.handle();
        let before = self.state.activation_tokens.len();
        let token = self.activation.get_activation_token(&handle, ());
        token.set_serial(serial, &self.seat);
        if let Some(app_id) = app_id {
            token.set_app_id(app_id.to_owned());
        }
        token.set_surface(&self.state.windows[window].surface);
        token.commit();
        session.roundtrip(self);
        assert_eq!(
            self.state.activation_tokens.len(),
            before + 1,
            "the session issued no activation token"
        );
        token.destroy();
        self.state.activation_tokens[before].clone()
    }

    pub(super) fn activate(&mut self, session: &mut HeadlessSession, window: usize, token: &str) {
        self.activation
            .activate(token.to_owned(), &self.state.windows[window].surface);
        session.roundtrip(self);
    }

    /// Activates and maximizes `window` in one client flush so both requests
    /// reach the broker in the same dispatch cycle.
    pub(super) fn activate_and_maximize(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        token: &str,
    ) {
        self.activation
            .activate(token.to_owned(), &self.state.windows[window].surface);
        self.state.windows[window].toplevel.set_maximized();
        session.roundtrip(self);
    }

    pub(super) fn start_drag(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        payload: &[u8],
    ) {
        self.start_drag_actions(
            session,
            window,
            serial,
            payload,
            wl_data_device_manager::DndAction::Copy,
        );
    }

    pub(super) fn start_drag_with_icon(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        payload: &[u8],
        size: (i32, i32),
    ) {
        self.start_drag_with_icon_rgba(
            session,
            window,
            serial,
            payload,
            size,
            &[0, 0, 0, 0].repeat((size.0 * size.1) as usize), // theme-ratchet: content
        );
    }

    /// Starts a real drag whose icon carries caller-owned premultiplied RGBA
    /// pixels, so a rendering test can positively witness icon composition.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_drag_with_icon_rgba(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        payload: &[u8],
        size: (i32, i32),
        pixels: &[u8],
    ) {
        let handle = self.handle();
        let source = self.data_device_manager.create_data_source(&handle, ());
        source.offer("text/uri-list".to_owned());
        if source.version() >= 3 {
            source.set_actions(wl_data_device_manager::DndAction::Copy);
        }
        self.state
            .data
            .sources
            .push((source.clone(), payload.to_vec()));
        let icon = self.compositor.create_surface(&handle, usize::MAX);
        let surface = &self.state.windows[window].surface;
        self.data_device()
            .start_drag(Some(&source), surface, Some(&icon), serial);
        self.paint_whole_surface(&icon, size, pixels);
        session.roundtrip(self);
    }

    pub(super) fn accept_drag(&mut self, session: &mut HeadlessSession, serial: u32) {
        let (offer, mime_types) = self
            .state
            .data
            .drag_offer
            .clone()
            .expect("no drag is over this probe");
        offer.accept(serial, mime_types.first().cloned());
        if offer.version() >= 3 {
            offer.set_actions(
                wl_data_device_manager::DndAction::Copy,
                wl_data_device_manager::DndAction::Copy,
            );
        }
        session.roundtrip(self);
    }

    pub(super) fn receive_drop(
        &mut self,
        session: &mut HeadlessSession,
        source: &mut Probe,
    ) -> Vec<u8> {
        let (offer, mime_types) = self
            .state
            .data
            .drag_offer
            .clone()
            .expect("nothing was dropped on this probe");
        let (mut reader, writer) = std::io::pipe().expect("a transfer pipe");
        offer.receive(mime_types[0].clone(), writer.as_fd());
        drop(writer);
        session.roundtrip(self);
        // The source is asked on its own connection, writes and closes its
        // end; nothing else holds the pipe open.
        session.roundtrip(source);
        assert!(
            !source.state.data.source_requests.is_empty(),
            "the drag source was never asked for its data"
        );
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read the drop");
        if offer.version() >= 3 {
            offer.finish();
        }
        offer.destroy();
        session.roundtrip(self);
        bytes
    }

    pub(super) fn set_selection(
        &mut self,
        session: &mut HeadlessSession,
        serial: u32,
        mime_type: &str,
        payload: &[u8],
    ) {
        self.set_selection_types(session, serial, &[mime_type], payload);
    }
    pub(super) fn set_selection_types(
        &mut self,
        session: &mut HeadlessSession,
        serial: u32,
        mime_types: &[&str],
        payload: &[u8],
    ) {
        let handle = self.handle();
        let source = self.data_device_manager.create_data_source(&handle, ());
        for mime_type in mime_types {
            source.offer((*mime_type).to_owned());
        }
        self.state
            .data
            .sources
            .push((source.clone(), payload.to_vec()));
        self.data_device().set_selection(Some(&source), serial);
        session.roundtrip(self);
    }

    pub(super) fn withhold_copies(&mut self) {
        self.state.data.withhold_sends = true;
    }

    pub(super) fn withheld_copies(&self) -> usize {
        self.state.data.withheld.len()
    }

    pub(super) fn answer_withheld_copies(&mut self) {
        self.state.data.withhold_sends = false;
        for (mut file, payload) in self.state.data.withheld.drain(..) {
            let _ = file.write_all(&payload);
        }
    }

    pub(super) fn read_selection(
        &mut self,
        session: &mut HeadlessSession,
        source: &mut Probe,
    ) -> Vec<u8> {
        let (offer, mime_types) = self
            .state
            .data
            .selection
            .clone()
            .expect("the desktop offered this program no selection");
        let (mut reader, writer) = std::io::pipe().expect("a transfer pipe");
        offer.receive(mime_types[0].clone(), writer.as_fd());
        drop(writer);
        session.roundtrip(self);
        session.roundtrip(source);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).expect("read the selection");
        bytes
    }

    pub(super) fn begin_paste(
        &mut self,
        session: &mut HeadlessSession,
        mime_type: &str,
    ) -> std::io::PipeReader {
        let (offer, mime_types) = self
            .state
            .data
            .selection
            .clone()
            .expect("the desktop offered this program no selection");
        assert!(
            mime_types.iter().any(|offered| offered == mime_type),
            "the desktop offered this program {mime_types:?}, not {mime_type}"
        );
        let (reader, writer) = std::io::pipe().expect("a transfer pipe");
        offer.receive(mime_type.to_owned(), writer.as_fd());
        drop(writer);
        session.roundtrip(self);
        reader
    }

    /// Pastes mime_type and reads all bytes while driving serve to pump the Wayland/X11 copy source
    /// without blocking.
    pub(super) fn paste_as(
        &mut self,
        session: &mut HeadlessSession,
        mime_type: &str,
        mut serve: impl FnMut(&mut HeadlessSession),
    ) -> Vec<u8> {
        let mut reader = self.begin_paste(session, mime_type);
        let reading = std::thread::Builder::new()
            .name("headless-paste".to_owned())
            .spawn(move || {
                let mut bytes = Vec::new();
                reader.read_to_end(&mut bytes).map(|_| bytes)
            })
            .expect("start reading the paste");
        session.wait_for("the paste to be written", |session| {
            serve(session);
            reading.is_finished()
        });
        reading
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .expect("read the paste")
    }

    pub(super) fn offer_inlay(&mut self, session: &mut HeadlessSession, role: &str) -> usize {
        let handle = self.handle();
        let index = self.state.inlays.len();
        let surface = self.compositor.create_surface(&handle, usize::MAX);
        let inlay = self
            .shell_inlays
            .get_inlay(&surface, role.to_owned(), &handle, index);
        surface.commit();
        self.state.inlays.push(ProbeInlay {
            surface,
            _inlay: inlay,
            size: None,
        });
        session.roundtrip(self);
        index
    }

    pub(super) fn draw_inlay_rgba(
        &mut self,
        session: &mut HeadlessSession,
        inlay: usize,
        pixels: &[u8],
    ) {
        let inlay = &self.state.inlays[inlay];
        let size = inlay
            .size
            .filter(|(width, height)| *width > 0 && *height > 0)
            .expect("the shell gave the inlay a box");
        self.paint_whole_surface(&inlay.surface, size, pixels);
        session.roundtrip(self);
    }

    pub(super) fn draw_inlay(&mut self, session: &mut HeadlessSession, inlay: usize) {
        let size = self.state.inlays[inlay]
            .size
            .filter(|(width, height)| *width > 0 && *height > 0)
            .expect("the shell gave the inlay a box");
        let surface = self.state.inlays[inlay].surface.clone();
        self.commit_blank_surface(&surface, size);
        session.roundtrip(self);
    }

    pub(super) fn last_key_serial(&self, key: u32, pressed: bool) -> Option<u32> {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::Key {
                    key: received,
                    pressed: state,
                    serial,
                } if *received == key && *state == pressed => Some(*serial),
                _ => None,
            })
    }

    pub(super) fn last_touch_down(&self) -> Option<u32> {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::TouchDown { serial, .. } => Some(*serial),
                _ => None,
            })
    }

    pub(super) fn last_press(&self) -> Option<u32> {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::Button {
                    pressed: true,
                    serial,
                    ..
                } => Some(*serial),
                _ => None,
            })
    }

    pub(super) fn scrolled(&self) -> (f64, f64) {
        self.state
            .events
            .iter()
            .fold((0.0, 0.0), |(x, y), event| match event {
                ProbeEvent::Scroll {
                    horizontal: true,
                    value,
                } => (x + value, y),
                ProbeEvent::Scroll {
                    horizontal: false,
                    value,
                } => (x, y + value),
                _ => (x, y),
            })
    }

    pub(super) fn keys(&self) -> Vec<(u32, bool)> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Key { key, pressed, .. } => Some((*key, *pressed)),
                _ => None,
            })
            .collect()
    }

    pub(super) fn keys_for(&self, key: u32) -> Vec<bool> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Key {
                    key: received,
                    pressed,
                    ..
                } if *received == key => Some(*pressed),
                _ => None,
            })
            .collect()
    }

    pub(super) fn has_key(&self, key: u32, pressed: bool) -> bool {
        self.state.events.iter().any(|event| {
            matches!(
                event,
                ProbeEvent::Key {
                    key: received,
                    pressed: state,
                    ..
                } if *received == key && *state == pressed
            )
        })
    }

    pub(super) fn buttons(&self) -> Vec<(u32, bool)> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Button {
                    button, pressed, ..
                } => Some((*button, *pressed)),
                _ => None,
            })
            .collect()
    }

    pub(super) fn buttons_for(&self, button: u32) -> Vec<bool> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Button {
                    button: received,
                    pressed,
                    ..
                } if *received == button => Some(*pressed),
                _ => None,
            })
            .collect()
    }

    pub(super) fn has_button(&self, button: u32, pressed: bool) -> bool {
        self.state.events.iter().any(|event| {
            matches!(
                event,
                ProbeEvent::Button {
                    button: received,
                    pressed: state,
                    ..
                } if *received == button && *state == pressed
            )
        })
    }

    pub(super) fn relative_motions(&self) -> Vec<(f64, f64, f64, f64)> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Relative {
                    dx,
                    dy,
                    dx_unaccelerated,
                    dy_unaccelerated,
                } => Some((*dx, *dy, *dx_unaccelerated, *dy_unaccelerated)),
                _ => None,
            })
            .collect()
    }

    pub(super) fn touch_downs_for(&self, window: usize) -> Vec<i32> {
        self.state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::TouchDown {
                    window: target, id, ..
                } if *target == window => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// Whether the last keyboard focus event this probe received put the keyboard in `window`.
    pub(super) fn has_keyboard(&self, window: usize) -> bool {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ProbeEvent::KeyboardEnter { window: entered } => Some(*entered == window),
                ProbeEvent::KeyboardLeave { .. } => Some(false),
                _ => None,
            })
            == Some(true)
    }

    pub(super) fn has_pointer_enter(&self, window: usize) -> bool {
        self.state.events.iter().any(
            |event| matches!(event, ProbeEvent::PointerEnter { window: w, .. } if *w == window),
        )
    }

    pub(super) fn has_keyboard_enter(&self, window: usize) -> bool {
        self.state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::KeyboardEnter { window: w } if *w == window))
    }

    pub(super) fn has_keyboard_leave(&self, window: usize) -> bool {
        self.state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::KeyboardLeave { window: w } if *w == window))
    }

    /// Binds count extra wl_pointer objects on this connection to amplify motion/input into heavy
    /// socket traffic (recorded in ProbeState::pointer_copies).
    pub(super) fn add_pointers(&mut self, session: &mut HeadlessSession, count: u32) {
        let handle = self.queue.handle();
        for _ in 0..count {
            let place = u32::try_from(self.pointer_copies.len()).expect("a countable pointer");
            self.pointer_copies
                .push(self.seat.get_pointer(&handle, place));
        }
        session.roundtrip(self);
    }

    /// Binds one relative pointer per Self::pointer_copies entry so locked-pointer relative motion
    /// saturates the socket like absolute motion.
    pub(super) fn add_relative_pointers(&mut self, session: &mut HeadlessSession) {
        let handle = self.queue.handle();
        let existing = self._relative_pointer_copies.len();
        for pointer in &self.pointer_copies[existing..] {
            self._relative_pointer_copies
                .push(self.relative_pointers.get_relative_pointer(
                    pointer,
                    &handle,
                    CopyRelativePointer,
                ));
        }
        session.roundtrip(self);
    }

    pub(super) fn pointer_copy_count(&self) -> u32 {
        self.pointer_copies.len().try_into().unwrap()
    }

    pub(super) fn hide_cursor_from_copy(
        &mut self,
        session: &mut HeadlessSession,
        place: u32,
        serial: u32,
    ) {
        self.pointer_copies[place as usize].set_cursor(serial, None, 0, 0);
        session.roundtrip(self);
    }

    pub(super) fn release_keyboard(&mut self, session: &mut HeadlessSession) {
        self.keyboard.release();
        session.roundtrip(self);
    }

    pub(super) fn release_pointer(&mut self, session: &mut HeadlessSession) {
        self.pointer.release();
        session.roundtrip(self);
    }

    pub(super) fn forget_events(&mut self, session: &mut HeadlessSession) {
        session.roundtrip(self);
        self.state.events.clear();
        self.state.surface_events.clear();
    }

    pub(super) fn pick_window_process(&mut self, session: &mut HeadlessSession) -> usize {
        let (name, advertised) = *self
            .state
            .globals
            .get("seeddesk_widget_inspector_manager_v1")
            .expect("the session advertises the widget inspector");
        assert!(
            advertised >= 3,
            "the widget inspector is older than its window-process pick"
        );
        let handle = self.queue.handle();
        let manager: SeeddeskWidgetInspectorManagerV1 = self.registry.bind(name, 3, &handle, ());
        let index = self.state.window_process_picks.len();
        self.state.window_process_picks.push(None);
        self.picks.push(manager.pick_window_process(&handle, index));
        manager.destroy();
        session.roundtrip(self);
        index
    }

    pub(super) fn destroy_window_process_pick(
        &mut self,
        session: &mut HeadlessSession,
        pick: usize,
    ) {
        self.picks[pick].destroy();
        session.roundtrip(self);
    }

    pub(super) fn process_id(&self) -> Option<u32> {
        self.connecting_process
            .as_ref()
            .map(|process| process.child.id())
    }

    pub(super) fn disconnect(self, session: &mut HeadlessSession) {
        drop(self);
        session.settle();
    }

    #[track_caller]
    pub(super) fn independent_output_binding(&mut self, name: &str) -> wl_output::WlOutput {
        let global = self
            .state
            .outputs
            .iter()
            .find(|output| output.name.as_deref() == Some(name))
            .unwrap()
            .global;
        self.registry.bind(global, 4, &self.queue.handle(), ())
    }

    #[track_caller]
    pub(super) fn xdg_output_for(&mut self, output: &wl_output::WlOutput) -> ZxdgOutputV1 {
        let (name, _) = self.state.globals["zxdg_output_manager_v1"];
        let manager: ZxdgOutputManagerV1 = self.registry.bind(name, 3, &self.queue.handle(), ());
        manager.get_xdg_output(output, &self.queue.handle(), ())
    }

    pub(super) fn presentation_feedback(&self, surface: &wl_surface::WlSurface, tag: u32) {
        let manager: WpPresentation = self.bind_global("wp_presentation", 1);
        manager.feedback(surface, &self.handle(), tag);
    }

    #[track_caller]
    pub(super) fn take_withheld_copy(&mut self) -> File {
        self.state
            .data
            .withheld
            .pop()
            .expect("a withheld source request")
            .0
    }

    pub(super) fn data_device_version(&mut self, session: &mut HeadlessSession, version: u32) {
        if let Some(device) = self.data_device.take() {
            device.release();
        }
        self.data_device_manager = self.bind_global("wl_data_device_manager", version);
        self.data_device = Some(self.data_device_manager.get_data_device(
            self.seat(),
            &self.handle(),
            (),
        ));
        session.roundtrip(self);
    }

    pub(super) fn extra_data_device(&self, version: u32) -> wl_data_device::WlDataDevice {
        let manager: wl_data_device_manager::WlDataDeviceManager =
            self.bind_global("wl_data_device_manager", version);
        manager.get_data_device(self.seat(), &self.handle(), ())
    }

    #[track_caller]
    pub(super) fn latest_data_source(&self) -> wl_data_source::WlDataSource {
        self.state.data.sources.last().unwrap().0.clone()
    }

    pub(super) fn drag_offers(&self) -> Vec<wl_data_offer::WlDataOffer> {
        self.state
            .data
            .offers
            .iter()
            .map(|(offer, _)| offer.clone())
            .collect()
    }

    #[track_caller]
    pub(super) fn start_drag_actions(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        payload: &[u8],
        actions: wl_data_device_manager::DndAction,
    ) {
        self.start_drag_types(
            session,
            window,
            serial,
            &["text/uri-list"],
            payload,
            actions,
        );
    }

    /// Starts a drag from window offering mime_types verbatim, preserving any duplicates.
    #[track_caller]
    pub(super) fn start_drag_types(
        &mut self,
        session: &mut HeadlessSession,
        window: usize,
        serial: u32,
        mime_types: &[&str],
        payload: &[u8],
        actions: wl_data_device_manager::DndAction,
    ) {
        let source = self
            .data_device_manager
            .create_data_source(&self.handle(), ());
        for mime_type in mime_types {
            source.offer((*mime_type).to_owned());
        }
        if source.version() >= 3 {
            source.set_actions(actions);
        }
        self.state
            .data
            .sources
            .push((source.clone(), payload.to_vec()));
        self.data_device().start_drag(
            Some(&source),
            &self.state.windows[window].surface,
            None,
            serial,
        );
        session.roundtrip(self);
    }
}

#[track_caller]
fn send_chunked_payload(
    payload: &str,
    mut send_chunk: impl FnMut(String),
    send_last: impl FnOnce(String),
) {
    let parts = widget_payload_parts(payload);
    let (last, earlier) = parts.split_last().unwrap();
    for part in earlier {
        send_chunk((*part).to_owned());
    }
    send_last((*last).to_owned());
}

macro_rules! probe_dispatch {
    ($proxy:ty, $data:ty => |$state:pat_param, $object:pat_param, $event:pat_param, $user_data:pat_param| $body:block) => {
        impl ::wayland_client::Dispatch<$proxy, $data>
            for $crate::compositor::headless::probe::ProbeState
        {
            fn event(
                $state: &mut Self,
                $object: &$proxy,
                $event: <$proxy as ::wayland_client::Proxy>::Event,
                $user_data: &$data,
                _: &::wayland_client::Connection,
                _: &::wayland_client::QueueHandle<Self>,
            ) $body
        }
    };
    ($proxy:ty, $data:ty => |$state:pat_param, $object:pat_param, $event:pat_param, $user_data:pat_param, $handle:pat_param| $body:block) => {
        impl ::wayland_client::Dispatch<$proxy, $data>
            for $crate::compositor::headless::probe::ProbeState
        {
            fn event(
                $state: &mut Self,
                $object: &$proxy,
                $event: <$proxy as ::wayland_client::Proxy>::Event,
                $user_data: &$data,
                _: &::wayland_client::Connection,
                $handle: &::wayland_client::QueueHandle<Self>,
            ) $body
        }
    };
}
pub(super) use probe_dispatch;

impl Drop for Probe {
    /// Shut down the socket so inherited fds in forked children do not keep the connection open.
    fn drop(&mut self) {
        crate::socket_end::end_socket(&self.connection.backend().poll_fd());
    }
}

impl ProbeState {
    fn window_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.windows
            .iter()
            .position(|window| &window.surface == surface)
    }

    fn surface_of(&self, surface: &wl_surface::WlSurface) -> Option<ProbeSurface> {
        self.window_of(surface)
            .map(ProbeSurface::Window)
            .or_else(|| {
                self.popups
                    .iter()
                    .position(|popup| &popup.surface == surface)
                    .map(ProbeSurface::Popup)
            })
    }
}

probe_dispatch!(wl_registry::WlRegistry, () => |state, registry, event, _, handle| {
    match event {
        wl_registry::Event::Global {
            name,
            interface,
            version,
        } => {
            // Bind every wl_output (v4+) whenever announced so surfaces can be tracked by output
            // name.
            if interface == "wl_output" && version >= 4 {
                let output = registry.bind(name, 4, handle, ());
                state.outputs.push(ProbeOutput {
                    global: name,
                    output,
                    name: None,
                });
            }
            state.globals.insert(interface, (name, version));
        }
        wl_registry::Event::GlobalRemove { name } => {
            if let Some(index) = state
                .outputs
                .iter()
                .position(|output| output.global == name)
            {
                state.outputs.remove(index).output.release();
            }
        }
        _ => {}
    }
});

probe_dispatch!(wl_output::WlOutput, () => |state, output, event, _| {
    if let wl_output::Event::Name { name } = event {
        if let Some(known) = state
            .outputs
            .iter_mut()
            .find(|known| &known.output == output)
        {
            known.name = Some(name);
        }
    }
});

struct FrameOf(usize);

probe_dispatch!(wl_callback::WlCallback, FrameOf => |state, _, event, frame| {
    if let wl_callback::Event::Done { .. } = event {
        if let Some(window) = state.windows.get_mut(frame.0) {
            window.frames_done += 1;
        }
    }
});

struct PopupSurface(usize);

probe_dispatch!(xdg_surface::XdgSurface, PopupSurface => |state, surface, event, popup| {
    if let xdg_surface::Event::Configure { serial } = event {
        surface.ack_configure(serial);
        if let Some(popup) = state.popups.get_mut(popup.0) {
            popup.configured = true;
        }
    }
});

probe_dispatch!(xdg_popup::XdgPopup, usize => |state, _, event, popup| {
    let Some(popup) = state.popups.get_mut(*popup) else {
        return;
    };
    match event {
        xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } => {
            popup.placed = Some((x, y, width, height));
            if width > 0 && height > 0 {
                popup.size = (width, height);
            }
        }
        xdg_popup::Event::PopupDone => popup.dismissed = true,
        _ => {}
    }
});

probe_dispatch!(wl_touch::WlTouch, () => |state, _, event, _| {
    match event {
        wl_touch::Event::Down {
            serial,
            surface,
            id,
            x,
            y,
            ..
        } => {
            if let Some(window) = state.window_of(&surface) {
                state.events.push(ProbeEvent::TouchDown {
                    window,
                    id,
                    x,
                    y,
                    serial,
                });
            }
        }
        wl_touch::Event::Motion { id, x, y, .. } => {
            state.events.push(ProbeEvent::TouchMotion { id, x, y });
        }
        wl_touch::Event::Up { id, .. } => state.events.push(ProbeEvent::TouchUp { id }),
        wl_touch::Event::Frame => state.events.push(ProbeEvent::TouchFrame),
        wl_touch::Event::Cancel => state.events.push(ProbeEvent::TouchCancel),
        _ => {}
    }
});

probe_dispatch!(wl_callback::WlCallback, () => |state, _, event, _| {
    if let wl_callback::Event::Done { .. } = event {
        state.synced = true;
    }
});

probe_dispatch!(xdg_wm_base::XdgWmBase, () => |state, shell, event, _| {
    if let xdg_wm_base::Event::Ping { serial } = event {
        state.pings.push(serial);
        if state.answer_pings {
            shell.pong(serial);
        }
    }
});

probe_dispatch!(xdg_surface::XdgSurface, usize => |state, surface, event, window| {
    if let xdg_surface::Event::Configure { serial } = event {
        surface.ack_configure(serial);
        if let Some(window) = state.windows.get_mut(*window) {
            window.configured = true;
            let configure = window.pending;
            window.configures.push(configure);
        }
    }
});

probe_dispatch!(xdg_toplevel::XdgToplevel, usize => |state, _, event, window| {
    let Some(window) = state.windows.get_mut(*window) else {
        return;
    };
    match event {
        xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } => {
            if width > 0 && height > 0 {
                window.size = (width, height);
            }
            let states = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|state| u32::from_ne_bytes(*state))
                .collect::<Vec<_>>();
            let has = |wanted: xdg_toplevel::State| states.contains(&(wanted as u32));
            window.pending = ProbeConfigure {
                width,
                height,
                maximized: has(xdg_toplevel::State::Maximized),
                fullscreen: has(xdg_toplevel::State::Fullscreen),
                activated: has(xdg_toplevel::State::Activated),
            };
        }
        xdg_toplevel::Event::Close => {
            window.close_requested = true;
            window.close_requests += 1;
        }
        _ => {}
    }
});

probe_dispatch!(seeddesk_inlay_v1::SeeddeskInlayV1, usize => |state, _, event, inlay| {
    let seeddesk_inlay_v1::Event::Configure { width, height } = event else {
        unreachable!("seeddesk-shell-v1 declares no other inlay event");
    };
    if let Some(inlay) = state.inlays.get_mut(*inlay) {
        inlay.size = Some((width, height));
    }
});

probe_dispatch!(wl_keyboard::WlKeyboard, () => |state, _, event, _| {
    match event {
        wl_keyboard::Event::Enter { surface, .. } => {
            state.keyboard_surface = state.surface_of(&surface);
            if let Some(surface) = state.keyboard_surface {
                state
                    .surface_events
                    .push(ProbeSurfaceEvent::KeyboardEnter(surface));
            }
            if let Some(window) = state.window_of(&surface) {
                state.events.push(ProbeEvent::KeyboardEnter { window });
            }
        }
        wl_keyboard::Event::Leave { surface, .. } => {
            state.keyboard_surface = None;
            if let Some(surface) = state.surface_of(&surface) {
                state
                    .surface_events
                    .push(ProbeSurfaceEvent::KeyboardLeave(surface));
            }
            if let Some(window) = state.window_of(&surface) {
                state.events.push(ProbeEvent::KeyboardLeave { window });
            }
        }
        wl_keyboard::Event::Key {
            key,
            state: key_state,
            serial,
            ..
        } => {
            let pressed = key_state == WEnum::Value(wl_keyboard::KeyState::Pressed);
            state.surface_events.push(ProbeSurfaceEvent::Key {
                surface: state.keyboard_surface,
                key,
                pressed,
            });
            state.events.push(ProbeEvent::Key {
                key,
                pressed,
                serial,
            });
        }
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => state.events.push(ProbeEvent::Modifiers {
            depressed: mods_depressed,
            latched: mods_latched,
            locked: mods_locked,
            group,
        }),
        wl_keyboard::Event::RepeatInfo { rate, delay } => {
            state.repeat_info = Some((rate, delay));
        }
        wl_keyboard::Event::Keymap { fd, size, .. } => {
            use std::os::unix::fs::FileExt;
            let mut text = vec![0; usize::try_from(size).expect("a keymap's size")];
            File::from(fd)
                .read_exact_at(&mut text, 0)
                .expect("read the keymap the keyboard was sent");
            let end = text
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(text.len());
            state
                .keymaps
                .push(String::from_utf8_lossy(&text[..end]).into_owned());
        }
        _ => {}
    }
});

probe_dispatch!(wl_pointer::WlPointer, () => |state, _, event, _| {
    match event {
        wl_pointer::Event::Enter {
            surface,
            serial,
            surface_x,
            surface_y,
        } => {
            state.pointer_window = state.window_of(&surface);
            state.pointer_surface = state.surface_of(&surface);
            if let Some(surface) = state.pointer_surface {
                state
                    .surface_events
                    .push(ProbeSurfaceEvent::PointerEnter(surface));
                state.surface_events.push(ProbeSurfaceEvent::PointerAt {
                    surface,
                    x: surface_x,
                    y: surface_y,
                });
            }
            if let Some(window) = state.pointer_window {
                state
                    .events
                    .push(ProbeEvent::PointerEnter { window, serial });
                state.events.push(ProbeEvent::PointerAt {
                    window,
                    x: surface_x,
                    y: surface_y,
                });
            }
        }
        wl_pointer::Event::Leave { surface, .. } => {
            state.pointer_window = None;
            state.pointer_surface = None;
            if let Some(surface) = state.surface_of(&surface) {
                state
                    .surface_events
                    .push(ProbeSurfaceEvent::PointerLeave(surface));
            }
            if let Some(window) = state.window_of(&surface) {
                state.events.push(ProbeEvent::PointerLeave { window });
            }
        }
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            if let Some(surface) = state.pointer_surface {
                state.surface_events.push(ProbeSurfaceEvent::PointerAt {
                    surface,
                    x: surface_x,
                    y: surface_y,
                });
            }
            if let Some(window) = state.pointer_window {
                state.events.push(ProbeEvent::PointerAt {
                    window,
                    x: surface_x,
                    y: surface_y,
                });
            }
        }
        wl_pointer::Event::Button {
            serial,
            button,
            state: button_state,
            ..
        } => {
            let pressed = button_state == WEnum::Value(wl_pointer::ButtonState::Pressed);
            state.surface_events.push(ProbeSurfaceEvent::Button {
                surface: state.pointer_surface,
                button,
                pressed,
                serial,
            });
            state.events.push(ProbeEvent::Button {
                button,
                pressed,
                serial,
            });
        }
        wl_pointer::Event::Axis { axis, value, .. } => {
            state.events.push(ProbeEvent::Scroll {
                horizontal: axis == WEnum::Value(wl_pointer::Axis::HorizontalScroll),
                value,
            });
        }
        wl_pointer::Event::AxisSource { axis_source } => {
            state.events.push(ProbeEvent::ScrollSource {
                continuous: axis_source == WEnum::Value(wl_pointer::AxisSource::Continuous),
            });
        }
        _ => {}
    }
});

probe_dispatch!(wl_pointer::WlPointer, u32 => |state, _, event, place| {
    let told = match event {
        wl_pointer::Event::Enter {
            serial,
            surface_x,
            surface_y,
            ..
        } => ProbePointerCopyEvent::Enter {
            serial,
            x: surface_x,
            y: surface_y,
        },
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => ProbePointerCopyEvent::Motion {
            x: surface_x,
            y: surface_y,
        },
        wl_pointer::Event::Frame => ProbePointerCopyEvent::Frame,
        wl_pointer::Event::Leave { .. } => ProbePointerCopyEvent::Left,
        wl_pointer::Event::Button {
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } => ProbePointerCopyEvent::Pressed,
        _ => return,
    };
    state.pointer_copies.push((*place, told));
});

probe_dispatch!(ClientWindowMenu, usize => |state, _, event, window| {
    let seeddesk_window_menu_v1::Event::Activated { tag } = event else {
        unreachable!("seeddesk-window-menu-v1 declares no other window menu event");
    };
    state.events.push(ProbeEvent::WindowMenuActivated {
        window: *window,
        tag,
    });
});

probe_dispatch!(ClientPressTrigger, usize => |state, _, event, window| {
    let seeddesk_press_trigger_v1::Event::Triggered = event else {
        unreachable!("seeddesk-press-trigger-v1 declares no other trigger event");
    };
    state
        .events
        .push(ProbeEvent::PressTriggered { window: *window });
});

probe_dispatch!(SeeddeskWindowProcessPickV1, usize => |state, _, event, pick| {
    state.window_process_picks[*pick] = Some(match event {
        seeddesk_window_process_pick_v1::Event::Picked {
            pid,
            start_ticks_hi,
            start_ticks_lo,
        } => Ok((
            pid,
            (u64::from(start_ticks_hi) << 32) | u64::from(start_ticks_lo),
        )),
        seeddesk_window_process_pick_v1::Event::Cancelled { reason } => Err(reason),
        _ => unreachable!("seeddesk-widget-inspector-v1 declares no other process pick event"),
    });
});

probe_dispatch!(xdg_activation_token_v1::XdgActivationTokenV1, () => |state, _, event, _| {
    if let xdg_activation_token_v1::Event::Done { token } = event {
        state.activation_tokens.push(token);
    }
});

impl Dispatch<wl_data_device::WlDataDevice, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { surface, id, .. } => {
                state.data.drag_enters += 1;
                state.data.drag_entered = state.window_of(&surface);
                state.data.drag_offer = id.and_then(|offer| {
                    state
                        .data
                        .offers
                        .iter()
                        .find(|(known, _)| *known == offer)
                        .cloned()
                });
            }
            wl_data_device::Event::Leave => {
                state.data.drag_entered = None;
            }
            wl_data_device::Event::Motion { .. } => {
                state.data.drag_motions += 1;
            }
            wl_data_device::Event::Drop => {
                state.data.dropped = true;
            }
            wl_data_device::Event::Selection { id } => {
                state.data.selection = id.and_then(|offer| {
                    state
                        .data
                        .offers
                        .iter()
                        .find(|(known, _)| *known == offer)
                        .cloned()
                });
            }
            _ => {}
        }
    }

    ::wayland_client::event_created_child!(ProbeState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

probe_dispatch!(wl_data_offer::WlDataOffer, () => |state, offer, event, _| {
    if matches!(
        event,
        wl_data_offer::Event::SourceActions { .. } | wl_data_offer::Event::Action { .. }
    ) {
        assert!(
            offer.version() >= 3,
            "version-3 event sent to a legacy offer"
        );
    }
    if let wl_data_offer::Event::Offer { mime_type } = event {
        match state
            .data
            .offers
            .iter_mut()
            .find(|(known, _)| known == offer)
        {
            Some((_, mime_types)) => mime_types.push(mime_type),
            None => state.data.offers.push((offer.clone(), vec![mime_type])),
        }
        if let Some((current, mime_types)) = &mut state.data.drag_offer {
            if current == offer {
                *mime_types = state
                    .data
                    .offers
                    .iter()
                    .find(|(known, _)| known == offer)
                    .map(|(_, mime_types)| mime_types.clone())
                    .unwrap_or_default();
            }
        }
    }
});

probe_dispatch!(wl_data_source::WlDataSource, () => |state, source, event, _| {
    if matches!(
        event,
        wl_data_source::Event::Action { .. }
            | wl_data_source::Event::DndDropPerformed
            | wl_data_source::Event::DndFinished
    ) {
        assert!(
            source.version() >= 3,
            "version-3 event sent to a legacy source"
        );
    }
    let kind = match &event {
        wl_data_source::Event::Send { .. } => Some("send"),
        wl_data_source::Event::DndDropPerformed => Some("drop-performed"),
        wl_data_source::Event::DndFinished => Some("finished"),
        wl_data_source::Event::Cancelled => Some("cancelled"),
        _ => None,
    };
    if let Some(kind) = kind {
        state.data.events_by_source.push((source.clone(), kind));
    }
    match event {
        wl_data_source::Event::Send { mime_type, fd } => {
            state.data.source_requests.push(mime_type);
            let mut file = File::from(fd);
            if let Some((_, payload)) =
                state.data.sources.iter().find(|(known, _)| known == source)
            {
                if state.data.withhold_sends {
                    state.data.withheld.push((file, payload.clone()));
                } else {
                    let _ = file.write_all(payload);
                }
            }
        }
        wl_data_source::Event::Action {
            dnd_action: WEnum::Value(action),
        } => {
            state.data.source_action = Some(action.bits());
            state.data.source_action_events += 1;
        }
        wl_data_source::Event::DndDropPerformed => {
            state.data.source_dropped = true;
            state.data.source_events.push("drop-performed");
        }
        wl_data_source::Event::DndFinished => {
            state.data.source_finished = true;
            state.data.source_events.push("finished");
        }
        wl_data_source::Event::Cancelled => {
            state.data.source_cancelled = true;
            state.data.source_events.push("cancelled");
        }
        _ => {}
    }
});

#[derive(Clone, Copy)]
struct CopyRelativePointer;

probe_dispatch!(ZwpRelativePointerV1, CopyRelativePointer => |_, _, _, _| {});

probe_dispatch!(ZwpRelativePointerV1, () => |state, _, event, _| {
    if let zwp_relative_pointer_v1::Event::RelativeMotion {
        dx,
        dy,
        dx_unaccel,
        dy_unaccel,
        ..
    } = event
    {
        state.surface_events.push(ProbeSurfaceEvent::Relative {
            surface: state.pointer_surface,
            dx,
            dy,
            dx_unaccelerated: dx_unaccel,
            dy_unaccelerated: dy_unaccel,
        });
        state.events.push(ProbeEvent::Relative {
            dx,
            dy,
            dx_unaccelerated: dx_unaccel,
            dy_unaccelerated: dy_unaccel,
        });
    }
});

probe_dispatch!(ZwpLockedPointerV1, () => |state, _, event, _| {
    match event {
        zwp_locked_pointer_v1::Event::Locked => state.events.push(ProbeEvent::PointerLocked),
        zwp_locked_pointer_v1::Event::Unlocked => state.events.push(ProbeEvent::PointerUnlocked),
        _ => {}
    }
});

::wayland_client::delegate_noop!(ProbeState: ignore WpCursorShapeManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore WpCursorShapeDeviceV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpPointerConstraintsV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpRelativePointerManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore XdgToplevelDragManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore XdgToplevelDragV1);
::wayland_client::delegate_noop!(ProbeState: ignore wl_compositor::WlCompositor);
::wayland_client::delegate_noop!(ProbeState: ignore wl_shm::WlShm);
::wayland_client::delegate_noop!(ProbeState: ignore wl_shm_pool::WlShmPool);
::wayland_client::delegate_noop!(ProbeState: ignore wl_buffer::WlBuffer);
::wayland_client::delegate_noop!(ProbeState: ignore wl_seat::WlSeat);
::wayland_client::delegate_noop!(ProbeState: ignore wl_data_device_manager::WlDataDeviceManager);
::wayland_client::delegate_noop!(ProbeState: ignore SeeddeskWidgetInspectorManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore ClientWindowMenuManager);
::wayland_client::delegate_noop!(ProbeState: ignore ClientPressTriggerManager);
::wayland_client::delegate_noop!(ProbeState: ignore ClientHostCardManager);
::wayland_client::delegate_noop!(ProbeState: ignore ClientHostCard);
::wayland_client::delegate_noop!(ProbeState: ignore xdg_activation_v1::XdgActivationV1);
::wayland_client::delegate_noop!(ProbeState: ignore seeddesk_shell_v1::SeeddeskShellV1);
::wayland_client::delegate_noop!(ProbeState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1);
::wayland_client::delegate_noop!(ProbeState: ignore xdg_positioner::XdgPositioner);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpIdleInhibitManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpIdleInhibitorV1);
::wayland_client::delegate_noop!(ProbeState: ignore wl_subcompositor::WlSubcompositor);
::wayland_client::delegate_noop!(ProbeState: ignore wl_subsurface::WlSubsurface);
::wayland_client::delegate_noop!(ProbeState: ignore ZxdgOutputManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZxdgOutputV1);
::wayland_client::delegate_noop!(ProbeState: ignore WpPresentation);
::wayland_client::delegate_noop!(ProbeState: ignore WpFractionalScaleManagerV1);

probe_dispatch!(wl_surface::WlSurface, usize => |state, surface, event, _| {
    let (entered, output) = match event {
        wl_surface::Event::Enter { output } => (true, output),
        wl_surface::Event::Leave { output } => (false, output),
        _ => return,
    };
    let name = state
        .outputs
        .iter()
        .find(|known| known.output == output)
        .and_then(|known| known.name.clone())
        .unwrap_or_else(|| format!("unnamed display {}", output.id()));
    state
        .surface_outputs
        .push((surface.id().protocol_id(), name.clone(), entered));
    let Some(window) = state.window_of(surface) else {
        return;
    };
    if entered {
        state.windows[window].outputs.insert(name.clone());
        state.events.push(ProbeEvent::SurfaceEnter {
            window,
            output: name,
        });
    } else {
        state.windows[window].outputs.remove(&name);
        state.events.push(ProbeEvent::SurfaceLeave {
            window,
            output: name,
        });
    }
});

probe_dispatch!(SeeddeskWidgetInspectorV1, usize => |state, proxy, event, window| {
    match event {
        seeddesk_widget_inspector_v1::Event::ObservePointerTarget {
            enabled,
            observation,
        } => {
            state
                .widgets
                .entry(*window)
                .or_default()
                .pointer_observation = (enabled == 1).then_some(observation);
        }
        seeddesk_widget_inspector_v1::Event::AssistPointer {
            request,
            observation,
            revision_hi,
            revision_lo,
            target,
            operation,
            ..
        } => {
            if let Some(operation) =
                crate::desktop_protocol::PointerOperation::from_wire(operation)
            {
                state
                    .widgets
                    .entry(*window)
                    .or_default()
                    .pointer_actions
                    .push(ProbeAssistedPointer {
                        request,
                        observation,
                        target,
                        revision: (u64::from(revision_hi) << 32) | u64::from(revision_lo),
                        operation,
                    });
            }
        }
        seeddesk_widget_inspector_v1::Event::ObserveTargetGeometry {
            enabled,
            observation,
        } => {
            state
                .widgets
                .entry(*window)
                .or_default()
                .geometry_observation = (enabled != 0).then_some(observation);
        }
        seeddesk_widget_inspector_v1::Event::Inspect { query, x, y } => {
            state.widget_queries.push((*window, query, x, y));
            let Some(payload) = state
                .widgets
                .get(window)
                .and_then(|w| w.inspection.as_ref())
            else {
                proxy.unavailable(query);
                return;
            };
            let encoded = serde_json::to_string(payload).expect("encode probe hierarchy");
            send_chunked_payload(
                &encoded,
                |part| proxy.result_chunk(query, part),
                |last| proxy.result(query, last),
            );
        }
        seeddesk_widget_inspector_v1::Event::Inventory { query, max_nodes } => {
            state.widget_inventory_requests.push((*window, max_nodes));
            let Some(payload) = state.widgets.get(window).and_then(|w| w.inventory.as_ref())
            else {
                proxy.inventory_unavailable(query);
                return;
            };
            let encoded = serde_json::to_string(payload).expect("encode probe inventory");
            send_chunked_payload(
                &encoded,
                |part| proxy.inventory_result_chunk(query, part),
                |last| proxy.inventory_result(query, last),
            );
        }
        seeddesk_widget_inspector_v1::Event::CallChunk { part, .. } => {
            state
                .widgets
                .entry(*window)
                .or_default()
                .call_parts
                .push_str(&part);
        }
        seeddesk_widget_inspector_v1::Event::Call { query, request } => {
            let widgets = state.widgets.entry(*window).or_default();
            let request = std::mem::take(&mut widgets.call_parts) + &request;
            widgets.calls.push((query, request));
        }
        seeddesk_widget_inspector_v1::Event::CallFile {
            query,
            index,
            file,
            size_high,
            size_low,
            name,
        } => {
            state
                .widgets
                .entry(*window)
                .or_default()
                .call_files
                .push(ProbeCallFile {
                    query,
                    index,
                    file: std::fs::File::from(file),
                    size: (u64::from(size_high) << 32) | u64::from(size_low),
                    name,
                });
        }
        seeddesk_widget_inspector_v1::Event::PressOrigin { serial, own } => {
            state
                .widgets
                .entry(*window)
                .or_default()
                .press_origins
                .push((serial, own));
        }
        _ => unreachable!("seeddesk-widget-inspector-v1 declares no other inspector event"),
    }
});

probe_dispatch!(SeeddeskWidgetPickV1, usize => |state, _, event, index| {
    let pick = &mut state.widget_picks[*index];
    assert!(
        pick.answer.is_none(),
        "a picker received more than one terminal answer"
    );
    match event {
        seeddesk_widget_pick_v1::Event::PickedChunk { part } => {
            pick.parts.push_str(&part);
            pick.chunks += 1;
        }
        seeddesk_widget_pick_v1::Event::Picked { payload } => {
            pick.parts.push_str(&payload);
            pick.answer = Some(Ok(
                serde_json::from_str(&pick.parts).expect("decode picked hierarchy")
            ));
        }
        seeddesk_widget_pick_v1::Event::Cancelled { reason } => pick.answer = Some(Err(reason)),
        _ => unreachable!("seeddesk-widget-inspector-v1 declares no other widget pick event"),
    }
});

probe_dispatch!(WpPresentationFeedback, u32 => |state, _, event, tag| {
    match event {
        wp_presentation_feedback::Event::Presented { flags, .. } => {
            state.events.push(ProbeEvent::Presented(*tag));
            state.presentation_flags.push((*tag, flags.into()));
        }
        wp_presentation_feedback::Event::Discarded => {
            state.events.push(ProbeEvent::Discarded(*tag));
        }
        _ => {}
    }
});

probe_dispatch!(WpFractionalScaleV1, u32 => |state, _, event, surface| {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        state.fractional_scales.push((*surface, scale));
    }
});

/// Receives one SCM_RIGHTS fd alongside its 1-byte payload; returns WouldBlock when nothing has
/// arrived.
fn receive_descriptor(stream: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0_u8; 1];
    let mut part = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    // Room for exactly one descriptor's control message, aligned for its
    // header.
    let mut control = [0_u64; 4];
    // SAFETY: plain data the call fills in.
    let mut message = unsafe { std::mem::zeroed::<libc::msghdr>() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    // SAFETY: every pointer names storage that outlives the call.
    let received =
        unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut message, libc::MSG_CMSG_CLOEXEC) };
    if received < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel filled the control buffer `message` points at.
    let header = unsafe { libc::CMSG_FIRSTHDR(&raw const message) };
    // SAFETY: a header the kernel wrote, read only once it is known to be one.
    if received == 0
        || header.is_null()
        || unsafe {
            (*header).cmsg_level != libc::SOL_SOCKET || (*header).cmsg_type != libc::SCM_RIGHTS
        }
    {
        return Err(io::Error::other("the peer handed over no descriptor"));
    }
    // SAFETY: an SCM_RIGHTS payload holds at least one new descriptor, which
    // is now this process's to own.
    Ok(unsafe {
        OwnedFd::from_raw_fd(std::ptr::read_unaligned(
            libc::CMSG_DATA(header).cast::<libc::c_int>(),
        ))
    })
}
