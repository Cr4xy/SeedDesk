//! In-process protocol fixtures. Requests are dispatched and flushed explicitly.
use crate::{
    input::{SeatHandler, SeatState},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        selection::{
            data_device::{ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler},
            ext_data_control, primary_selection, wlr_data_control, SelectionHandler,
        },
        shm::{ShmHandler, ShmState},
    },
};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::Arc,
};
use wayland_server::{
    backend::ClientData,
    protocol::{wl_compositor, wl_surface::WlSurface},
    Client, Display, DisplayHandle, Resource,
};

#[derive(Default, Debug)]
struct ClientState {
    compositor: CompositorClientState,
}
impl ClientData for ClientState {}

pub(crate) struct State {
    compositor: CompositorState,
    shm: ShmState,
    seat: SeatState<Self>,
    surfaces: Vec<WlSurface>,
    pub commits: Vec<WlSurface>,
    pub syncobj: Option<crate::wayland::drm_syncobj::DrmSyncobjState>,
    pub pointer_bound:
        Option<fn(&mut Self, &crate::input::Seat<Self>, &wayland_server::protocol::wl_pointer::WlPointer)>,
    /// Selection globals a test creates when it needs them.
    pub data_device: Option<DataDeviceState>,
    pub ext_data_control: Option<ext_data_control::DataControlState>,
    pub wlr_data_control: Option<wlr_data_control::DataControlState>,
    pub refuse_data_control: bool,
    pub primary_selection: Option<primary_selection::PrimarySelectionState>,
    xdg_shell: crate::wayland::shell::xdg::XdgShellState,
    /// Every popup the shell handed to the compositor, tracked as a desktop
    /// compositor tracks them.
    pub popups: crate::desktop::PopupManager,
    pub new_popups: usize,
    /// Popup callbacks the shell made, in order.
    pub popup_events: Vec<&'static str>,
    /// Input-method popups the compositor was handed.
    pub ime_popups: usize,
    /// A handle `new_popup` reads, as a compositor's callback may.
    pub ime_probe: Option<crate::wayland::input_method::InputMethodHandle>,
    /// Complete updates the engine made to a compositor-local field.
    pub local_updates: Vec<crate::wayland::input_method::LocalTextInputUpdate>,
    /// How often the compositor was told of a refused subsurface nesting.
    pub subsurface_nesting_refusals: usize,
    /// The dmabuf globals a test creates with [`Fixture::dmabuf_global`].
    pub dmabuf: crate::wayland::dmabuf::DmabufState,
}
impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        self.surfaces.push(surface.clone());
    }
    fn commit(&mut self, surface: &WlSurface) {
        self.commits.push(surface.clone());
    }
    fn subsurface_nesting_limit_exceeded(&mut self, _surface: &WlSurface) {
        self.subsurface_nesting_refusals += 1;
    }
}
impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat
    }
    fn pointer_bound(
        &mut self,
        seat: &crate::input::Seat<Self>,
        pointer: &wayland_server::protocol::wl_pointer::WlPointer,
    ) {
        if let Some(bound) = self.pointer_bound {
            bound(self, seat, pointer);
        }
    }
}
impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _: &wayland_server::protocol::wl_buffer::WlBuffer) {}
}
impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl SelectionHandler for State {
    type SelectionUserData = ();
}
impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {
    type Context = ();
}
impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        self.data_device.as_ref().unwrap()
    }
}
impl ext_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &ext_data_control::DataControlState {
        self.ext_data_control.as_ref().unwrap()
    }

    fn data_control_may_observe(&self, _client: &Client) -> bool {
        !self.refuse_data_control
    }
}
impl wlr_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &wlr_data_control::DataControlState {
        self.wlr_data_control.as_ref().unwrap()
    }

    fn data_control_may_observe(&self, _client: &Client) -> bool {
        !self.refuse_data_control
    }
}
impl primary_selection::PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &primary_selection::PrimarySelectionState {
        self.primary_selection.as_ref().unwrap()
    }
}
impl crate::wayland::tablet_manager::TabletSeatHandler for State {}
crate::delegate_relative_pointer!(State);
crate::delegate_pointer_gestures!(State);
crate::delegate_tablet_manager!(State);
crate::delegate_data_device!(State);
crate::delegate_ext_data_control!(State);
crate::delegate_data_control!(State);
crate::delegate_primary_selection!(State);
crate::delegate_compositor!(State);
crate::delegate_seat!(State);
crate::delegate_shm!(State);
crate::delegate_text_input_manager!(State);
crate::delegate_input_method_manager!(State);
crate::delegate_pointer_constraints!(State);
crate::delegate_output!(State);
crate::delegate_presentation!(State);
crate::delegate_drm_syncobj!(State);
crate::delegate_xdg_shell!(State);
crate::delegate_dmabuf!(State);
impl crate::wayland::dmabuf::DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut crate::wayland::dmabuf::DmabufState {
        &mut self.dmabuf
    }
    fn dmabuf_imported(
        &mut self,
        _: &crate::wayland::dmabuf::DmabufGlobal,
        _: crate::backend::allocator::dmabuf::Dmabuf,
        notifier: crate::wayland::dmabuf::ImportNotifier,
    ) {
        notifier.failed();
    }
}
impl crate::wayland::shell::xdg::XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut crate::wayland::shell::xdg::XdgShellState {
        &mut self.xdg_shell
    }
    fn new_toplevel(&mut self, _: crate::wayland::shell::xdg::ToplevelSurface) {}
    fn new_popup(
        &mut self,
        surface: crate::wayland::shell::xdg::PopupSurface,
        _: crate::wayland::shell::xdg::PositionerState,
    ) {
        self.new_popups += 1;
        self.popup_events.push("new");
        // A popup on a parent without a root yet is not tracked.
        let _ = self.popups.track_popup(crate::desktop::PopupKind::Xdg(surface));
    }
    fn grab(&mut self, _: crate::wayland::shell::xdg::PopupSurface, _: wayland_server::protocol::wl_seat::WlSeat, _: crate::utils::Serial) {
        self.popup_events.push("grab");
    }
    fn reposition_request(
        &mut self,
        _: crate::wayland::shell::xdg::PopupSurface,
        _: crate::wayland::shell::xdg::PositionerState,
        _: u32,
    ) {
        self.popup_events.push("reposition");
    }
    fn popup_destroyed(&mut self, _: crate::wayland::shell::xdg::PopupSurface) {
        self.popup_events.push("destroyed");
    }
}
impl crate::wayland::drm_syncobj::DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut crate::wayland::drm_syncobj::DrmSyncobjState> {
        self.syncobj.as_mut()
    }
}
impl crate::wayland::output::OutputHandler for State {}
impl crate::wayland::pointer_constraints::PointerConstraintsHandler for State {
    fn new_constraint(&mut self, _: &WlSurface, _: &crate::input::pointer::PointerHandle<Self>) {}
    fn cursor_position_hint(
        &mut self,
        _: &WlSurface,
        _: &crate::input::pointer::PointerHandle<Self>,
        _: crate::utils::Point<f64, crate::utils::Logical>,
    ) {
    }
}
impl crate::wayland::input_method::InputMethodHandler for State {
    fn new_popup(&mut self, _: crate::wayland::input_method::PopupSurface) {
        self.ime_popups += 1;
        if let Some(probe) = &self.ime_probe {
            probe.has_local_text_input();
        }
    }
    fn local_text_input(
        &mut self,
        _: crate::wayland::input_method::LocalTextInputTarget,
        _: u32,
        update: crate::wayland::input_method::LocalTextInputUpdate,
    ) {
        self.local_updates.push(update);
    }
    fn dismiss_popup(&mut self, _: crate::wayland::input_method::PopupSurface) {}
    fn popup_repositioned(&mut self, _: crate::wayland::input_method::PopupSurface) {}
    fn parent_geometry(&self, _: &WlSurface) -> crate::utils::Rectangle<i32, crate::utils::Logical> {
        crate::utils::Rectangle::default()
    }
}

pub(crate) struct Fixture {
    pub display: Display<State>,
    pub state: State,
    pub client: Client,
    pub peer: UnixStream,
    compositor: wl_compositor::WlCompositor,
    next_id: u32,
}

/// A client connection set aside while another one is the fixture's active
/// client. [`Fixture::swap_connection`] exchanges them.
pub(crate) struct Connection {
    client: Client,
    peer: UnixStream,
    compositor: wl_compositor::WlCompositor,
    next_id: u32,
}

impl Connection {
    fn new(dh: &mut DisplayHandle) -> Self {
        let (peer, server) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let client = dh
            .insert_client(server, Arc::new(ClientState::default()))
            .unwrap();
        let compositor = client
            .create_resource::<wl_compositor::WlCompositor, _, State>(dh, 6, ())
            .unwrap();
        Self {
            client,
            peer,
            compositor,
            next_id: 2,
        }
    }
}
#[derive(Debug)]
pub(crate) struct Event {
    pub object: u32,
    pub opcode: u16,
    pub payload: Vec<u8>,
}
impl Fixture {
    pub fn new() -> Self {
        let display = Display::new().unwrap();
        let mut dh = display.handle();
        let state = State {
            compositor: CompositorState::new_v6::<State>(&dh),
            shm: ShmState::new::<State>(&dh, vec![]),
            seat: SeatState::new(),
            surfaces: Vec::new(),
            commits: Vec::new(),
            syncobj: None,
            pointer_bound: None,
            data_device: None,
            ext_data_control: None,
            wlr_data_control: None,
            refuse_data_control: false,
            primary_selection: None,
            xdg_shell: crate::wayland::shell::xdg::XdgShellState::new::<State>(&dh),
            popups: Default::default(),
            new_popups: 0,
            popup_events: Vec::new(),
            subsurface_nesting_refusals: 0,
            ime_popups: 0,
            ime_probe: None,
            local_updates: Vec::new(),
            dmabuf: crate::wayland::dmabuf::DmabufState::new(),
        };
        let Connection {
            client,
            peer,
            compositor,
            next_id,
        } = Connection::new(&mut dh);
        Self {
            display,
            state,
            client,
            peer,
            compositor,
            next_id,
        }
    }
    /// Connect another client and make it the active one. Returns the
    /// previously active connection.
    pub fn connect(&mut self) -> Connection {
        let mut previous = Connection::new(&mut self.handle());
        self.swap_connection(&mut previous);
        previous
    }
    /// Make `other` the active client, setting the active one aside in it.
    pub fn swap_connection(&mut self, other: &mut Connection) {
        std::mem::swap(&mut self.client, &mut other.client);
        std::mem::swap(&mut self.peer, &mut other.peer);
        std::mem::swap(&mut self.compositor, &mut other.compositor);
        std::mem::swap(&mut self.next_id, &mut other.next_id);
    }
    /// Close the active client's socket and dispatch. The server sees the
    /// hangup and destroys every object of that client in this one dispatch,
    /// as for a real disconnect.
    pub fn disconnect(&mut self) {
        self.peer.shutdown(std::net::Shutdown::Both).unwrap();
        self.display.dispatch_clients(&mut self.state).unwrap();
    }
    pub fn handle(&self) -> DisplayHandle {
        self.display.handle()
    }
    /// The default feedback a device offering `formats` with a linear layout
    /// states. The device is a render node's number; nothing opens it.
    pub fn dmabuf_feedback(formats: &[crate::backend::allocator::Fourcc]) -> crate::wayland::dmabuf::DmabufFeedback {
        use crate::backend::allocator::{Format, Modifier};
        let formats = formats.iter().map(|&code| Format {
            code,
            modifier: Modifier::Linear,
        });
        crate::wayland::dmabuf::DmabufFeedbackBuilder::new(libc::makedev(226, 128), formats)
            .build()
            .unwrap()
    }
    /// A dmabuf global made with `feedback` as its default feedback, as a
    /// compositor with a render node offers it.
    pub fn dmabuf_global(
        &mut self,
        feedback: &crate::wayland::dmabuf::DmabufFeedback,
    ) -> crate::wayland::dmabuf::DmabufGlobal {
        let dh = self.handle();
        self.state
            .dmabuf
            .create_global_with_default_feedback::<State>(&dh, feedback)
    }
    pub fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
    pub fn request(&mut self, object: u32, opcode: u16, payload: &[u32]) {
        let mut bytes = Vec::new();
        bytes.extend(object.to_ne_bytes());
        bytes.extend((((8 + payload.len() * 4) as u32) << 16 | u32::from(opcode)).to_ne_bytes());
        for word in payload {
            bytes.extend(word.to_ne_bytes());
        }
        self.peer.write_all(&bytes).unwrap();
        self.display.dispatch_clients(&mut self.state).unwrap();
    }
    pub fn bind_global<R: Resource + 'static>(&mut self, version: u32) -> R {
        let registry = self.next_id;
        self.next_id += 1;
        self.request(1, 1, &[registry]);
        let interface = R::interface().name;
        let name = self
            .events()
            .into_iter()
            .find_map(|event| {
                if event.object != registry || event.opcode != 0 {
                    return None;
                }
                let length = u32::from_ne_bytes(event.payload[4..8].try_into().unwrap()) as usize;
                (event.payload[8..8 + length - 1] == *interface.as_bytes())
                    .then(|| u32::from_ne_bytes(event.payload[..4].try_into().unwrap()))
            })
            .expect("fixture global is advertised");
        let mut payload = vec![name, interface.len() as u32 + 1];
        let mut string = interface.as_bytes().to_vec();
        string.push(0);
        while string.len() % 4 != 0 {
            string.push(0);
        }
        payload.extend(
            string
                .chunks_exact(4)
                .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap())),
        );
        let id = self.next_id;
        self.next_id += 1;
        payload.extend([version, id]);
        self.request(registry, 0, &payload);
        self.client
            .object_from_protocol_id::<R>(&self.handle(), id)
            .unwrap()
    }
    pub fn region(&mut self) -> wayland_server::protocol::wl_region::WlRegion {
        let id = self.next_id;
        self.next_id += 1;
        self.request(self.compositor.id().protocol_id(), 1, &[id]);
        self.client.object_from_protocol_id(&self.handle(), id).unwrap()
    }
    pub fn surface(&mut self) -> WlSurface {
        let id = self.next_id;
        self.next_id += 1;
        self.request(self.compositor.id().protocol_id(), 0, &[id]);
        self.state.surfaces.last().unwrap().clone()
    }
    /// A real SHM buffer built by protocol requests, with its storage owned
    /// by the server pool/buffer lifecycle rather than a synthetic resource.
    pub fn shm_buffer(&mut self) -> wayland_server::protocol::wl_buffer::WlBuffer {
        use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
        use std::{io::IoSlice, mem::MaybeUninit, os::fd::AsFd};
        use wayland_server::protocol::wl_shm::{Format, WlShm};
        let shm = self.bind_global::<WlShm>(1);
        let fd = rustix::fs::memfd_create("fixture-shm", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 4096).unwrap();
        let pool = self.new_id();
        let words = [shm.id().protocol_id(), 16 << 16, pool, 4096];
        let bytes = words.into_iter().flat_map(u32::to_ne_bytes).collect::<Vec<_>>();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        let descriptors = [fd.as_fd()];
        assert!(ancillary.push(SendAncillaryMessage::ScmRights(&descriptors)));
        let sent = sendmsg(
            &self.peer,
            &[IoSlice::new(&bytes)],
            &mut ancillary,
            SendFlags::empty(),
        )
        .unwrap();
        self.peer.write_all(&bytes[sent..]).unwrap();
        self.display.dispatch_clients(&mut self.state).unwrap();
        let buffer = self.new_id();
        self.request(pool, 0, &[buffer, 0, 8, 8, 32, Format::Argb8888 as u32]);
        self.request(pool, 1, &[]);
        self.client
            .object_from_protocol_id(&self.handle(), buffer)
            .unwrap()
    }

    pub fn events(&mut self) -> Vec<Event> {
        self.display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let mut block = [0; 4096];
        loop {
            match self.peer.read(&mut block) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&block[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("read protocol events: {e}"),
            }
        }
        let mut events = Vec::new();
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            let object = u32::from_ne_bytes(remaining[..4].try_into().unwrap());
            let header = u32::from_ne_bytes(remaining[4..8].try_into().unwrap());
            let size = (header >> 16) as usize;
            assert!(size >= 8 && size <= remaining.len());
            events.push(Event {
                object,
                opcode: header as u16,
                payload: remaining[8..size].to_vec(),
            });
            remaining = &remaining[size..];
        }
        events
    }
}
