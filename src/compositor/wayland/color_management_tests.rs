//! Real in-process Wayland wire tests: one serial pump, no clocks or threads.
use super::*;
use ::wayland_client::{
    protocol as wire, Connection, Dispatch as ClientDispatch, EventQueue, Proxy, QueueHandle,
};
use cm::wp_color_manager_v1::{Primaries, RenderIntent, TransferFunction};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client as cm;
use smithay::{
    delegate_compositor, delegate_output,
    output::PhysicalProperties,
    reexports::wayland_server::{backend::ClientData, Display},
    wayland::{
        buffer::BufferHandler,
        compositor::{CompositorClientState, CompositorHandler, CompositorState},
        output::{OutputHandler, OutputManagerState},
    },
};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    os::unix::net::UnixStream,
};

const SRGB_PRIMARIES: [i32; 8] = [
    640000, 330000, 300000, 600000, 150000, 60000, 312700, 329000,
];
const P3_PRIMARIES: [i32; 8] = [
    680000, 320000, 265000, 690000, 150000, 60000, 312700, 329000,
];

fn read_bytes(file: &mut File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

fn committed_identity(native: &WlSurface) -> Option<u64> {
    committed_surface_color(native)
        .description
        .map(|record| record.identity())
}

#[derive(Default)]
struct ClientState {
    compositor: CompositorClientState,
}
impl ClientData for ClientState {}
type FixtureOutput = (
    Output,
    Option<Arc<ImageDescriptionRecord>>,
    Arc<OutputColorLifetime>,
    smithay::reexports::wayland_server::backend::GlobalId,
);
struct Server {
    compositor: CompositorState,
    color: ColorManagementState,
    outputs: Vec<FixtureOutput>,
    output_bindings: Vec<(WlOutput, Arc<OutputColorLifetime>)>,
    surfaces: Vec<WlSurface>,
}
impl ColorManagementHandler for Server {
    fn color_management_state(&mut self) -> &mut ColorManagementState {
        &mut self.color
    }
    fn output_color_lifetime(&self, resource: &WlOutput) -> Option<Arc<OutputColorLifetime>> {
        self.output_bindings
            .iter()
            .find(|(bound, _)| bound == resource)
            .map(|(_, lifetime)| lifetime.clone())
    }
    fn output_image_description(&self, resource: &WlOutput) -> Option<Arc<ImageDescriptionRecord>> {
        let output = Output::from_resource(resource)?;
        self.outputs
            .iter()
            .find(|(o, _, _, _)| *o == output)
            .and_then(|(_, r, _, _)| r.clone())
    }
}
impl CompositorHandler for Server {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        self.surfaces.push(surface.clone());
    }
    fn commit(&mut self, _: &WlSurface) {}
}
impl BufferHandler for Server {
    fn buffer_destroyed(
        &mut self,
        _: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    ) {
    }
}
impl OutputHandler for Server {
    fn output_bound(&mut self, output: Output, resource: WlOutput) {
        let lifetime = self
            .outputs
            .iter()
            .find(|(o, _, _, _)| *o == output)
            .unwrap()
            .2
            .clone();
        self.output_bindings.push((resource, lifetime));
    }
}
delegate_compositor!(Server);
delegate_output!(Server);
delegate_color_management!(Server);

#[derive(Debug, PartialEq, Eq)]
enum DescriptionEvent {
    Ready(u64, bool),
    Failed(u32),
}
#[derive(Debug, PartialEq, Eq)]
enum InfoEvent {
    Primaries([i32; 8]),
    Named(u32),
    Tf(u32),
    Power(u32),
    Luminances(u32, u32, u32),
    Target([i32; 8]),
    TargetLuminance(u32, u32),
    Icc(u32),
    Done,
}
#[derive(Default)]
struct Events {
    globals: HashMap<String, Vec<u32>>,
    features: Vec<u32>,
    intents: Vec<u32>,
    tfs: Vec<u32>,
    primaries: Vec<u32>,
    manager_done: usize,
    descriptions: HashMap<wayland_client::backend::ObjectId, Vec<DescriptionEvent>>,
    information: HashMap<usize, Vec<InfoEvent>>,
    files: Vec<(usize, File, u32)>,
    preferred: Vec<(u64, bool)>,
    output_changes: usize,
    output_done: usize,
}
impl ClientDispatch<wire::wl_registry::WlRegistry, ()> for Events {
    fn event(
        s: &mut Self,
        _: &wire::wl_registry::WlRegistry,
        e: wire::wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wire::wl_registry::Event::Global {
            name, interface, ..
        } = e
        {
            s.globals.entry(interface).or_default().push(name);
        }
    }
}
impl ClientDispatch<cm::wp_color_manager_v1::WpColorManagerV1, ()> for Events {
    fn event(
        s: &mut Self,
        _: &cm::wp_color_manager_v1::WpColorManagerV1,
        e: cm::wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use cm::wp_color_manager_v1::Event::*;
        match e {
            SupportedIntent { render_intent } => s.intents.push(render_intent.into()),
            SupportedFeature { feature } => s.features.push(feature.into()),
            SupportedTfNamed { tf } => s.tfs.push(tf.into()),
            SupportedPrimariesNamed { primaries } => s.primaries.push(primaries.into()),
            Done => s.manager_done += 1,
            _ => panic!("unexpected manager event"),
        }
    }
}
impl ClientDispatch<cm::wp_image_description_v1::WpImageDescriptionV1, ()> for Events {
    fn event(
        s: &mut Self,
        o: &cm::wp_image_description_v1::WpImageDescriptionV1,
        e: cm::wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use cm::wp_image_description_v1::Event::*;
        s.descriptions.entry(o.id()).or_default().push(match e {
            Ready { identity } => DescriptionEvent::Ready(u64::from(identity), false),
            Ready2 {
                identity_hi,
                identity_lo,
            } => DescriptionEvent::Ready(
                (u64::from(identity_hi) << 32) | u64::from(identity_lo),
                true,
            ),
            Failed { cause, .. } => DescriptionEvent::Failed(cause.into()),
            _ => panic!("unexpected image event"),
        });
    }
}
impl ClientDispatch<cm::wp_image_description_info_v1::WpImageDescriptionInfoV1, usize> for Events {
    fn event(
        s: &mut Self,
        _: &cm::wp_image_description_info_v1::WpImageDescriptionInfoV1,
        e: cm::wp_image_description_info_v1::Event,
        key: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use cm::wp_image_description_info_v1::Event::*;
        let e = match e {
            Primaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => InfoEvent::Primaries([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            PrimariesNamed { primaries } => InfoEvent::Named(primaries.into()),
            TfNamed { tf } => InfoEvent::Tf(tf.into()),
            TfPower { eexp } => InfoEvent::Power(eexp),
            Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => InfoEvent::Luminances(min_lum, max_lum, reference_lum),
            TargetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => InfoEvent::Target([r_x, r_y, g_x, g_y, b_x, b_y, w_x, w_y]),
            TargetLuminance { min_lum, max_lum } => InfoEvent::TargetLuminance(min_lum, max_lum),
            IccFile { icc, icc_size } => {
                s.files.push((*key, File::from(icc), icc_size));
                InfoEvent::Icc(icc_size)
            }
            Done => InfoEvent::Done,
            _ => panic!("unexpected info event"),
        };
        s.information.entry(*key).or_default().push(e);
    }
}
impl
    ClientDispatch<
        cm::wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
        (),
    > for Events
{
    fn event(
        s: &mut Self,
        _: &cm::wp_color_management_surface_feedback_v1::WpColorManagementSurfaceFeedbackV1,
        e: cm::wp_color_management_surface_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use cm::wp_color_management_surface_feedback_v1::Event::*;
        s.preferred.push(match e {
            PreferredChanged { identity } => (u64::from(identity), false),
            PreferredChanged2 {
                identity_hi,
                identity_lo,
            } => (
                (u64::from(identity_hi) << 32) | u64::from(identity_lo),
                true,
            ),
            _ => panic!("unexpected feedback event"),
        });
    }
}
impl ClientDispatch<cm::wp_color_management_output_v1::WpColorManagementOutputV1, ()> for Events {
    fn event(
        s: &mut Self,
        _: &cm::wp_color_management_output_v1::WpColorManagementOutputV1,
        _: cm::wp_color_management_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.output_changes += 1;
    }
}
impl ClientDispatch<wire::wl_output::WlOutput, ()> for Events {
    fn event(
        s: &mut Self,
        _: &wire::wl_output::WlOutput,
        e: wire::wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(e, wire::wl_output::Event::Done) {
            s.output_done += 1;
        }
    }
}
::wayland_client::delegate_noop!(Events: ignore wire::wl_compositor::WlCompositor);
::wayland_client::delegate_noop!(Events: ignore wire::wl_surface::WlSurface);
::wayland_client::delegate_noop!(Events: ignore wire::wl_subcompositor::WlSubcompositor);
::wayland_client::delegate_noop!(Events: ignore wire::wl_subsurface::WlSubsurface);
::wayland_client::delegate_noop!(Events: ignore wire::wl_callback::WlCallback);
::wayland_client::delegate_noop!(Events: ignore cm::wp_color_management_surface_v1::WpColorManagementSurfaceV1);
::wayland_client::delegate_noop!(Events: ignore cm::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1);
::wayland_client::delegate_noop!(Events: ignore cm::wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1);
::wayland_client::delegate_noop!(Events: ignore cm::wp_image_description_reference_v1::WpImageDescriptionReferenceV1);

struct PeerClient {
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    registry: wire::wl_registry::WlRegistry,
}

impl PeerClient {
    fn connect(display: &mut Display<Server>, server: &mut Server) -> (Client, Self) {
        let (socket, peer) = UnixStream::pair().unwrap();
        let client = display
            .handle()
            .insert_client(peer, Arc::new(ClientState::default()))
            .unwrap();
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut peer_client = Self {
            connection,
            queue,
            events: Events::default(),
            registry,
        };
        Fixture::pump_parts(
            display,
            server,
            &peer_client.connection,
            &mut peer_client.queue,
            &mut peer_client.events,
        )
        .unwrap();
        (client, peer_client)
    }

    fn qh(&self) -> QueueHandle<Events> {
        self.queue.handle()
    }
}

struct Fixture {
    display: Display<Server>,
    server: Server,
    client: Client,
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    manager: cm::wp_color_manager_v1::WpColorManagerV1,
    compositor: wire::wl_compositor::WlCompositor,
    subs: wire::wl_subcompositor::WlSubcompositor,
    outputs: Vec<wire::wl_output::WlOutput>,
    registry: wire::wl_registry::WlRegistry,
}
impl Fixture {
    fn new(version: u32) -> Self {
        let mut display = Display::new().unwrap();
        let dh = display.handle();
        let color = ColorManagementState::new().unwrap();
        let compositor = CompositorState::new::<Server>(&dh);
        OutputManagerState::new();
        ColorManagementState::publish::<Server>(&dh);
        let outputs = (0..2)
            .map(|i| {
                let output = Output::new(
                    format!("fixture-{i}"),
                    PhysicalProperties {
                        size: (0, 0).into(),
                        subpixel: smithay::output::Subpixel::Unknown,
                        make: "fixture".into(),
                        model: "nominal".into(),
                    },
                );
                let global = output.create_global::<Server>(&dh);
                (
                    output,
                    Some(color.preferred()),
                    OutputColorLifetime::new(),
                    global,
                )
            })
            .collect();
        let mut server = Server {
            compositor,
            color,
            outputs,
            output_bindings: Vec::new(),
            surfaces: Vec::new(),
        };
        let (
            client,
            PeerClient {
                connection,
                queue,
                events,
                registry,
            },
        ) = PeerClient::connect(&mut display, &mut server);
        let qh = queue.handle();
        let manager = registry.bind(events.globals["wp_color_manager_v1"][0], version, &qh, ());
        let compositor = registry.bind(events.globals["wl_compositor"][0], 4, &qh, ());
        let subs = registry.bind(events.globals["wl_subcompositor"][0], 1, &qh, ());
        let outputs = events.globals["wl_output"]
            .iter()
            .map(|id| registry.bind(*id, 4, &qh, ()))
            .collect();
        let mut f = Self {
            display,
            server,
            client,
            connection,
            queue,
            events,
            manager,
            compositor,
            subs,
            outputs,
            registry,
        };
        f.pump();
        // Registry enumeration order is not an identity contract. Match the
        // fixture provider slots to the actual resources this client bound.
        let bound = f
            .outputs
            .iter()
            .map(|p| {
                let native: WlOutput = f
                    .client
                    .object_from_protocol_id(&f.display.handle(), p.id().protocol_id())
                    .unwrap();
                Output::from_resource(&native).unwrap()
            })
            .collect::<Vec<_>>();
        f.server
            .outputs
            .sort_by_key(|(output, _, _, _)| bound.iter().position(|o| o == output).unwrap());
        f
    }
    fn pump_parts(
        display: &mut Display<Server>,
        server: &mut Server,
        connection: &Connection,
        queue: &mut EventQueue<Events>,
        events: &mut Events,
    ) -> Result<(), ::wayland_client::DispatchError> {
        connection.display().sync(&queue.handle(), ());
        connection.flush().unwrap();
        display.dispatch_clients(server).unwrap();
        server.color.flush_pending();
        display.flush_clients().unwrap();
        connection.prepare_read().unwrap().read().unwrap();
        queue.dispatch_pending(events).map(|_| ())
    }
    fn pump(&mut self) {
        Self::pump_parts(
            &mut self.display,
            &mut self.server,
            &self.connection,
            &mut self.queue,
            &mut self.events,
        )
        .unwrap();
    }
    #[track_caller]
    fn error(&mut self, interface: &str, code: u32) {
        // Fatal errors can arrive from read() rather than dispatch_pending().
        self.connection.flush().unwrap();
        // Each error fixture queues fewer than 16 requests. Stop on the actual
        // fatal client state, with a request-derived bound, never elapsed time.
        for _ in 0..16 {
            self.display.dispatch_clients(&mut self.server).unwrap();
            self.server.color.flush_pending();
            if self
                .display
                .handle()
                .backend_handle()
                .get_client_data(self.client.id())
                .is_err()
            {
                break;
            }
        }
        assert!(
            self.display
                .handle()
                .backend_handle()
                .get_client_data(self.client.id())
                .is_err(),
            "expected the requests to put the client into a fatal protocol state"
        );
        self.display.flush_clients().unwrap();
        if interface == "wl_display" && code == 1 {
            // Peek raw wire bytes before libwayland-client swallows wl_display.no_memory as a
            // generic failure.
            let mut bytes = [0u8; 4096];
            let count = unsafe {
                libc::recv(
                    self.connection.backend().poll_fd().as_raw_fd(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            assert!(count > 0);
            let bytes = &bytes[..count as usize];
            let mut offset = 0;
            let mut found = false;
            while offset + 8 <= bytes.len() {
                let sender = u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
                let header = u32::from_ne_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
                let size = (header >> 16) as usize;
                assert!(size >= 8 && offset + size <= bytes.len());
                if sender == 1 && header & 0xffff == 0 {
                    assert!(size >= 20);
                    let object =
                        u32::from_ne_bytes(bytes[offset + 8..offset + 12].try_into().unwrap());
                    let error =
                        u32::from_ne_bytes(bytes[offset + 12..offset + 16].try_into().unwrap());
                    assert_eq!((object, error), (1, 1));
                    found = true;
                }
                offset += size;
            }
            assert!(
                found,
                "wl_display.no_memory was absent from actual wire events"
            );
        } else {
            if let Some(read) = self.connection.prepare_read() {
                let _ = read.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.events);
            let error = self
                .connection
                .protocol_error()
                .expect("expected wire protocol error");
            assert_eq!(error.object_interface, interface);
            assert_eq!(error.code, code);
        }
    }
    fn qh(&self) -> QueueHandle<Events> {
        self.queue.handle()
    }
    fn creator(
        &self,
    ) -> cm::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1 {
        self.manager.create_parametric_creator(&self.qh(), ())
    }
    #[track_caller]
    fn expect_error(version: u32, interface: &str, code: u32, f: impl FnOnce(&mut Self)) {
        let mut fixture = Self::new(version);
        f(&mut fixture);
        fixture.error(interface, code);
    }
    #[track_caller]
    fn expect_creator_error(
        version: u32,
        code: u32,
        f: impl FnOnce(
            &Self,
            &cm::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
        ),
    ) {
        Self::expect_error(
            version,
            "wp_image_description_creator_params_v1",
            code,
            |fixture| {
                let creator = fixture.creator();
                f(fixture, &creator);
            },
        );
    }
    fn connect_peer(&mut self) -> PeerClient {
        PeerClient::connect(&mut self.display, &mut self.server).1
    }
    fn pump_peer(&mut self, peer: &mut PeerClient) {
        Self::pump_parts(
            &mut self.display,
            &mut self.server,
            &peer.connection,
            &mut peer.queue,
            &mut peer.events,
        )
        .unwrap();
    }
    fn deliver_server_events(&mut self) {
        self.display.flush_clients().unwrap();
        self.connection.prepare_read().unwrap().read().unwrap();
        self.queue.dispatch_pending(&mut self.events).unwrap();
    }
    fn disconnect_client(&mut self) {
        let socket = UnixStream::from(
            self.connection
                .backend()
                .poll_fd()
                .try_clone_to_owned()
                .unwrap(),
        );
        socket.shutdown(std::net::Shutdown::Both).unwrap();
        self.display.dispatch_clients(&mut self.server).unwrap();
    }
    fn native_output(
        &self,
        client: &cm::wp_color_management_output_v1::WpColorManagementOutputV1,
    ) -> WlOutput {
        let resource: WpColorManagementOutputV1 = self
            .client
            .object_from_protocol_id(&self.display.handle(), client.id().protocol_id())
            .unwrap();
        resource.data::<OutputData>().unwrap().output.clone()
    }
    fn fetch_information(
        &mut self,
        image: &cm::wp_image_description_v1::WpImageDescriptionV1,
        key: usize,
    ) {
        image.get_information(&self.qh(), key);
        self.pump();
    }
    #[track_caller]
    fn assert_failed(&self, image: &cm::wp_image_description_v1::WpImageDescriptionV1, cause: u32) {
        assert_eq!(
            self.events.descriptions[&image.id()],
            [DescriptionEvent::Failed(cause)]
        );
    }
    fn v1_failed_parametric(
        &mut self,
    ) -> (
        wire::wl_surface::WlSurface,
        cm::wp_color_management_surface_v1::WpColorManagementSurfaceV1,
        WlSurface,
        cm::wp_image_description_v1::WpImageDescriptionV1,
    ) {
        let (surface, color, native) = self.surface();
        let feedback = self.manager.get_surface_feedback(&surface, &self.qh(), ());
        let failed = feedback.get_preferred_parametric(&self.qh(), ());
        self.pump();
        (surface, color, native, failed)
    }
    fn owned_object_weaks(
        &self,
        interface: &str,
    ) -> Vec<std::sync::Weak<dyn smithay::reexports::wayland_server::backend::ObjectData<Server>>>
    {
        let backend = self.display.handle().backend_handle();
        owned_objects(self, interface)
            .into_iter()
            .map(|id| Arc::downgrade(&backend.get_object_data::<Server>(id).unwrap()))
            .collect()
    }
    #[track_caller]
    fn single_owned_object_weak(
        &self,
        interface: &str,
    ) -> std::sync::Weak<dyn smithay::reexports::wayland_server::backend::ObjectData<Server>> {
        let mut weaks = self.owned_object_weaks(interface);
        assert_eq!(weaks.len(), 1);
        weaks.pop().unwrap()
    }
    #[track_caller]
    fn ready(&self, image: &cm::wp_image_description_v1::WpImageDescriptionV1) -> u64 {
        match self
            .events
            .descriptions
            .get(&image.id())
            .unwrap()
            .as_slice()
        {
            [DescriptionEvent::Ready(id, v2)] => {
                assert_eq!(*v2, image.version() >= 2);
                *id
            }
            e => panic!("not ready: {e:?}"),
        }
    }
    fn output_image(&mut self, index: usize) -> cm::wp_image_description_v1::WpImageDescriptionV1 {
        let output = self
            .manager
            .get_output(&self.outputs[index], &self.qh(), ());
        let image = output.get_image_description(&self.qh(), ());
        self.pump();
        image
    }
    fn named(
        &mut self,
        p: Primaries,
        t: TransferFunction,
    ) -> cm::wp_image_description_v1::WpImageDescriptionV1 {
        let creator = self.creator();
        creator.set_primaries_named(p);
        creator.set_tf_named(t);
        let image = creator.create(&self.qh(), ());
        self.pump();
        image
    }
    fn surface(
        &mut self,
    ) -> (
        wire::wl_surface::WlSurface,
        cm::wp_color_management_surface_v1::WpColorManagementSurfaceV1,
        WlSurface,
    ) {
        let surface = self.compositor.create_surface(&self.qh(), ());
        let color = self.manager.get_surface(&surface, &self.qh(), ());
        self.pump();
        let native = self.server.surfaces.last().unwrap().clone();
        (surface, color, native)
    }
}

#[test]
fn versioned_capabilities_ready_preferred_and_exact_information() {
    for version in 1..=3 {
        let mut f = Fixture::new(version);
        assert_eq!(f.events.intents, [0]);
        assert_eq!(f.events.features, [1]);
        assert_eq!(f.events.primaries, [1, 9]);
        assert_eq!(
            f.events.tfs,
            if version == 1 {
                vec![2, 9]
            } else {
                vec![2, 9, 14]
            }
        );
        assert_eq!(f.events.manager_done, 1);
        let (surface, _, _) = f.surface();
        let feedback = f.manager.get_surface_feedback(&surface, &f.qh(), ());
        let ordinary = feedback.get_preferred(&f.qh(), ());
        let parametric = feedback.get_preferred_parametric(&f.qh(), ());
        f.pump();
        let id = f.ready(&ordinary);
        assert_eq!(id, f.server.color.preferred().identity());
        assert_eq!(f.events.preferred, [(id, version >= 2)]);
        if version == 1 {
            f.assert_failed(&parametric, 0);
        } else {
            assert_eq!(f.ready(&parametric), id);
        }
        ordinary.get_information(&f.qh(), 1);
        ordinary.get_information(&f.qh(), 2);
        f.pump();
        assert_eq!(f.events.information[&1], f.events.information[&2]);
        if version == 1 {
            assert!(matches!(
                f.events.information[&1].as_slice(),
                [InfoEvent::Icc(_), InfoEvent::Done]
            ));
        } else {
            assert_eq!(
                f.events.information[&1],
                vec![
                    InfoEvent::Primaries(SRGB_PRIMARIES),
                    InfoEvent::Named(1),
                    InfoEvent::Tf(14),
                    InfoEvent::Luminances(2000, 80, 80),
                    InfoEvent::Target(SRGB_PRIMARIES),
                    InfoEvent::TargetLuminance(2000, 80),
                    InfoEvent::Done
                ]
            );
        }
        let gamma = f.named(Primaries::DisplayP3, TransferFunction::Gamma22);
        let gamma_id = f.ready(&gamma);
        assert_ne!(gamma_id, id);
        let r = f
            .server
            .color
            .prepare_description(SdrImageDescription::named(
                SdrPrimaries::DisplayP3,
                SdrTransfer::Gamma22,
            ))
            .unwrap();
        f.server.outputs[1].1 = Some(r);
        let output = f.output_image(1);
        assert_eq!(f.ready(&output), gamma_id);
        f.fetch_information(&output, 3);
        assert_eq!(
            f.events.information[&3],
            vec![
                InfoEvent::Primaries(P3_PRIMARIES),
                InfoEvent::Named(9),
                InfoEvent::Tf(2),
                InfoEvent::Power(22000),
                InfoEvent::Luminances(2000, 80, 80),
                InfoEvent::Target(P3_PRIMARIES),
                InfoEvent::TargetLuminance(2000, 80),
                InfoEvent::Done
            ]
        );
        if version >= 2 {
            let exact = f.named(Primaries::DisplayP3, TransferFunction::CompoundPower24);
            assert_ne!(f.ready(&exact), gamma_id);
        }
    }
}

fn matrix_record(f: &mut Fixture) -> Arc<ImageDescriptionRecord> {
    use seeddesk_core::color::{MatrixTrcDescription, TransferCurve};
    let base = SdrImageDescription::named(SdrPrimaries::DisplayP3, SdrTransfer::CompoundPower24)
        .matrix_trc();
    let gamma = SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::Gamma22).matrix_trc();
    let curves = [
        base.decode_trcs()[0].clone(),
        gamma.decode_trcs()[1].clone(),
        TransferCurve::identity(),
    ];
    f.server
        .color
        .prepare_description(SdrImageDescription::from_matrix_trc(
            MatrixTrcDescription::new(
                *base.device_to_d50(),
                base.chromatic_adaptation().copied(),
                curves,
            )
            .unwrap(),
        ))
        .unwrap()
}
#[test]
fn generated_icc_is_truthful_stable_read_only_and_has_independent_offsets() {
    for version in 1..=3 {
        let mut f = Fixture::new(version);
        let record = matrix_record(&mut f);
        let expected = record.description().generated_icc().unwrap();
        f.server.outputs[0].1 = Some(record.clone());
        let image = f.output_image(0);
        assert_eq!(f.ready(&image), record.identity());
        f.fetch_information(&image, 1);
        let (_, first, size) = f.events.files.last_mut().unwrap();
        assert!(*size <= 32768);
        assert_eq!(first.metadata().unwrap().len(), u64::from(*size));
        assert_eq!(first.stream_position().unwrap(), 0);
        let flags = unsafe { libc::fcntl(first.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
        let bytes = read_bytes(first);
        assert_eq!(bytes, expected.as_bytes());
        first.seek(SeekFrom::Start(7)).unwrap();
        // Another response MUST NOT inherit offset 7 from the first descriptor.
        f.fetch_information(&image, 2);
        let (_, second, _) = f.events.files.last_mut().unwrap();
        assert_eq!(second.stream_position().unwrap(), 0);
        assert_eq!(read_bytes(second), bytes);
        assert_eq!(f.events.information[&1], f.events.information[&2]);
        assert_eq!(
            f.events.information[&1],
            [InfoEvent::Icc(bytes.len() as u32), InfoEvent::Done]
        );
        assert_eq!(f.events.files[0].1.stream_position().unwrap(), 7);
        // Old object stays immutable even when output adopts a different encoding.
        f.server.outputs[0].1 = Some(f.server.color.preferred());
        f.fetch_information(&image, 3);
        assert_eq!(f.events.information[&3], f.events.information[&1]);
    }
}
#[test]
fn v1_ordinary_exact_srgb_icc_is_independent_too() {
    let mut f = Fixture::new(1);
    let image = f.output_image(0);
    f.fetch_information(&image, 1);
    let bytes = read_bytes(&mut f.events.files[0].1);
    f.fetch_information(&image, 2);
    assert_eq!(f.events.files[1].1.stream_position().unwrap(), 0);
    assert_eq!(read_bytes(&mut f.events.files[1].1), bytes);
}
#[test]
fn permission_is_per_object_even_when_output_and_client_share_record() {
    let mut f = Fixture::new(3);
    let client = f.named(Primaries::Srgb, TransferFunction::CompoundPower24);
    let output = f.output_image(0);
    assert_eq!(f.ready(&client), f.ready(&output));
    f.fetch_information(&output, 1);
    assert!(!f.events.information[&1].is_empty());
    client.get_information(&f.qh(), 2);
    f.error("wp_image_description_v1", 1);
}
#[test]
fn output_changes_unplug_and_object_destruction_preserve_ready_assignments() {
    let mut f = Fixture::new(3);
    let (surface, color, native) = f.surface();
    let feedback = f.manager.get_surface_feedback(&surface, &f.qh(), ());
    let preferred = feedback.get_preferred(&f.qh(), ());
    let output = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    let old = output.get_image_description(&f.qh(), ());
    f.pump();
    let old_id = f.ready(&old);
    assert_eq!(f.ready(&preferred), old_id);
    let record = matrix_record(&mut f);
    f.server.outputs[0].1 = Some(record.clone());
    let current = output.get_image_description(&f.qh(), ());
    f.pump();
    assert_eq!(f.ready(&current), record.identity());
    let native_output = Output::from_resource(&f.native_output(&output)).unwrap();
    // Unplug is provider state, independent of the lifetime of ready records.
    f.server.outputs[0].1 = None;
    let gone = output.get_image_description(&f.qh(), ());
    f.pump();
    f.assert_failed(&gone, 3);
    color.set_image_description(&current, RenderIntent::Perceptual);
    current.destroy();
    output.destroy();
    old.destroy();
    preferred.destroy();
    surface.commit();
    f.pump();
    let committed = committed_surface_color(&native);
    assert_eq!(committed.description.unwrap().identity(), record.identity());
    assert_eq!(committed.intent, Some(RenderingIntent::Perceptual));
    assert_eq!(committed.revision, 1);
    assert_eq!(native_output, f.server.outputs[0].0);
    let other = f.output_image(1);
    color.set_image_description(&other, RenderIntent::Perceptual);
    surface.commit();
    f.pump();
    assert_eq!(committed_identity(&native), Some(old_id));
    let preferred = feedback.get_preferred(&f.qh(), ());
    f.pump();
    assert_eq!(f.ready(&preferred), old_id);
}
#[test]
fn removed_output_global_stays_inert_after_the_same_output_is_republished() {
    let mut f = Fixture::new(3);
    let old_color = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    let reusable = old_color.get_image_description(&f.qh(), ());
    f.pump();
    let identity = f.ready(&reusable);
    let output = f.server.outputs[0].0.clone();
    f.server.outputs[0].2.retire();
    f.display
        .handle()
        .remove_global::<Server>(f.server.outputs[0].3.clone());
    let global = output.create_global::<Server>(&f.display.handle());
    f.server.outputs[0].2 = OutputColorLifetime::new();
    f.server.outputs[0].3 = global;
    f.pump();
    let new_output: wire::wl_output::WlOutput = f.registry.bind(
        *f.events.globals["wl_output"].last().unwrap(),
        4,
        &f.qh(),
        (),
    );
    let new_color = f.manager.get_output(&new_output, &f.qh(), ());
    let new_image = new_color.get_image_description(&f.qh(), ());
    let old_image = old_color.get_image_description(&f.qh(), ());
    // Even a NEW color object bound to the OLD wl_output must stay inert.
    let late_old_color = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    let late_old_image = late_old_color.get_image_description(&f.qh(), ());
    f.pump();
    assert_eq!(f.ready(&new_image), identity);
    for image in [&old_image, &late_old_image] {
        f.assert_failed(image, 3);
    }
    let native_new_output = f.native_output(&new_color);
    let changes = f.events.output_changes;
    f.server.color.notify_output_changed(&native_new_output);
    f.pump();
    assert_eq!(f.events.output_changes - changes, 1);
    let (surface, color, native) = f.surface();
    color.set_image_description(&reusable, RenderIntent::Perceptual);
    surface.commit();
    f.pump();
    assert_eq!(committed_identity(&native), Some(identity));
}
#[test]
fn synchronized_commits_keep_pending_unchanged_distinct_from_unset() {
    let mut f = Fixture::new(3);
    let (parent, _, _) = f.surface();
    let (child, color, native) = f.surface();
    let sub = f.subs.get_subsurface(&child, &parent, &f.qh(), ());
    f.pump();
    let image = f.named(Primaries::DisplayP3, TransferFunction::CompoundPower24);
    let id = f.ready(&image);
    color.set_image_description(&image, RenderIntent::Perceptual);
    image.destroy();
    child.commit();
    child.commit();
    f.pump();
    assert!(committed_surface_color(&native).description.is_none());
    parent.commit();
    f.pump();
    let first = committed_surface_color(&native);
    assert_eq!(first.description.unwrap().identity(), id);
    assert_eq!(first.revision, 1);
    child.commit();
    parent.commit();
    f.pump();
    assert_eq!(committed_surface_color(&native).revision, 1);
    color.unset_image_description();
    child.commit();
    f.pump();
    assert!(committed_surface_color(&native).description.is_some());
    parent.commit();
    f.pump();
    let unset = committed_surface_color(&native);
    assert!(unset.description.is_none());
    assert!(unset.intent.is_none());
    assert_eq!(unset.revision, 2);
    let image = f.output_image(0);
    color.set_image_description(&image, RenderIntent::Perceptual);
    child.commit();
    parent.commit();
    f.pump();
    assert_eq!(committed_surface_color(&native).revision, 3);
    color.destroy();
    child.commit();
    parent.commit();
    f.pump();
    assert!(committed_surface_color(&native).description.is_none());
    assert_eq!(committed_surface_color(&native).revision, 4);
    // Destruction releases the single-object slot immediately, before a commit.
    let replacement = f.manager.get_surface(&child, &f.qh(), ());
    replacement.set_image_description(&image, RenderIntent::Perceptual);
    sub.set_desync();
    child.commit();
    f.pump();
    assert!(committed_surface_color(&native).description.is_some());
    assert_eq!(committed_surface_color(&native).revision, 5);
}
#[test]
fn duplicate_and_inert_surface_errors_are_delivered_on_the_correct_objects() {
    Fixture::expect_error(3, "wp_color_manager_v1", 1, |f| {
        let (surface, _, _) = f.surface();
        f.manager.get_surface(&surface, &f.qh(), ());
    });
    Fixture::expect_error(3, "wp_color_management_surface_v1", 2, |f| {
        let (surface, color, _) = f.surface();
        surface.destroy();
        color.unset_image_description();
    });
    let mut f = Fixture::new(3);
    let (surface, color, _) = f.surface();
    surface.destroy();
    color.destroy();
    f.pump();
    Fixture::expect_error(3, "wp_color_management_surface_feedback_v1", 0, |f| {
        let (surface, _, _) = f.surface();
        let feedback = f.manager.get_surface_feedback(&surface, &f.qh(), ());
        surface.destroy();
        feedback.get_preferred(&f.qh(), ());
    });
}
#[test]
fn invalid_description_and_intent_are_fatal_and_do_not_change_state() {
    let mut f = Fixture::new(1);
    let (_, color, native, failed) = f.v1_failed_parametric();
    color.set_image_description(&failed, RenderIntent::Perceptual);
    f.error("wp_color_management_surface_v1", 1);
    assert!(committed_surface_color(&native).description.is_none());
    Fixture::expect_error(3, "wp_color_management_surface_v1", 0, |f| {
        let (_, color, _) = f.surface();
        let image = f.output_image(0);
        color.set_image_description(&image, RenderIntent::Relative);
    });
    Fixture::expect_error(1, "wp_image_description_v1", 0, |f| {
        let (_, _, _, failed) = f.v1_failed_parametric();
        failed.get_information(&f.qh(), 1);
    });
}
#[test]
fn creator_errors_and_unadvertised_features_use_xml_codes() {
    Fixture::expect_creator_error(3, 0, |f, p| {
        p.create(&f.qh(), ());
    });
    Fixture::expect_creator_error(3, 1, |_, p| {
        p.set_tf_named(TransferFunction::Gamma22);
        p.set_tf_named(TransferFunction::Gamma22);
    });
    Fixture::expect_creator_error(3, 1, |_, p| {
        p.set_primaries_named(Primaries::Srgb);
        p.set_primaries_named(Primaries::DisplayP3);
    });
    for version in 1..=3 {
        Fixture::expect_creator_error(version, 3, |_, p| {
            p.set_tf_named(TransferFunction::St2084Pq);
        });
        Fixture::expect_creator_error(version, 4, |_, p| {
            p.set_primaries_named(Primaries::Bt2020);
        });
        Fixture::expect_creator_error(version, 2, |_, p| p.set_tf_power(22000));
        Fixture::expect_error(version, "wp_color_manager_v1", 0, |f| {
            f.manager.create_icc_creator(&f.qh(), ());
        });
        Fixture::expect_error(version, "wp_color_manager_v1", 0, |f| {
            f.manager.create_windows_scrgb(&f.qh(), ());
        });
    }
    Fixture::expect_creator_error(1, 3, |_, p| {
        p.set_tf_named(TransferFunction::CompoundPower24);
    });
    Fixture::expect_error(3, "wp_color_manager_v1", 0, |f| {
        f.manager.create_windows_bt2100(&f.qh(), ());
    });
}
#[test]
fn optional_content_metadata_is_validated_then_rejected_without_false_ready() {
    for version in 1..=3 {
        let mut f = Fixture::new(version);
        let p = f.creator();
        p.set_primaries_named(Primaries::Srgb);
        p.set_tf_named(TransferFunction::Gamma22);
        p.set_max_cll(70);
        p.set_max_fall(60);
        let image = p.create(&f.qh(), ());
        f.pump();
        f.assert_failed(&image, 1);
        Fixture::expect_creator_error(version, 5, |f, p| {
            p.set_primaries_named(Primaries::Srgb);
            p.set_tf_named(TransferFunction::Gamma22);
            p.set_max_cll(60);
            p.set_max_fall(70);
            p.create(&f.qh(), ());
        });
    }
}
#[test]
fn weak_history_is_pruned_and_ids_never_recycle() {
    let mut f = Fixture::new(3);
    let first = matrix_record(&mut f);
    let id = first.identity();
    let weak = Arc::downgrade(&first);
    let same = matrix_record(&mut f);
    assert!(Arc::ptr_eq(&first, &same));
    drop(first);
    drop(same);
    assert!(weak.upgrade().is_none());
    let second = matrix_record(&mut f);
    assert!(second.identity() > id);
    assert_eq!(f.server.color.records.len(), 5);
}

#[test]
fn output_notifications_cover_clients_deduplicate_done_and_guard_old_output_versions() {
    let mut f = Fixture::new(3);
    let output = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    let _second_color = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    let legacy: wire::wl_output::WlOutput =
        f.registry
            .bind(f.events.globals["wl_output"][0], 1, &f.qh(), ());
    let _legacy_color = f.manager.get_output(&legacy, &f.qh(), ());
    f.pump();
    // A second real client has a separate wl_output resource for the same output.
    let mut peer = f.connect_peer();
    let manager: cm::wp_color_manager_v1::WpColorManagerV1 = peer.registry.bind(
        peer.events.globals["wp_color_manager_v1"][0],
        2,
        &peer.qh(),
        (),
    );
    let wl_output: wire::wl_output::WlOutput =
        peer.registry
            .bind(peer.events.globals["wl_output"][0], 4, &peer.qh(), ());
    let other = manager.get_output(&wl_output, &peer.qh(), ());
    f.pump_peer(&mut peer);
    let before = (
        f.events.output_changes,
        f.events.output_done,
        peer.events.output_changes,
        peer.events.output_done,
    );
    let native = f.native_output(&output);
    let record = matrix_record(&mut f);
    f.server.outputs[0].1 = Some(record.clone());
    f.server.color.notify_output_changed(&native);
    f.pump();
    f.pump_peer(&mut peer);
    assert_eq!(f.events.output_changes - before.0, 3);
    assert_eq!(f.events.output_done - before.1, 1);
    assert_eq!(peer.events.output_changes - before.2, 1);
    assert_eq!(peer.events.output_done - before.3, 1);
    let image = other.get_image_description(&peer.qh(), ());
    f.pump_peer(&mut peer);
    assert_eq!(
        peer.events.descriptions[&image.id()],
        [DescriptionEvent::Ready(record.identity(), true)]
    );
    // Destroying wl_output leaves the color object and provider association live.
    f.outputs[0].release();
    let still_live = output.get_image_description(&f.qh(), ());
    f.pump();
    assert_eq!(f.ready(&still_live), record.identity());
}

#[test]
fn unsupported_parametric_setters_and_unknown_enumerants_are_rejected() {
    let [rx, ry, gx, gy, bx, by, wx, wy] = SRGB_PRIMARIES;
    for feature in 0..4 {
        Fixture::expect_creator_error(3, 2, |_, creator| match feature {
            0 => creator.set_primaries(rx, ry, gx, gy, bx, by, wx, wy),
            1 => creator.set_luminances(2000, 80, 80),
            2 => creator.set_mastering_display_primaries(rx, ry, gx, gy, bx, by, wx, wy),
            3 => creator.set_mastering_luminance(2000, 80),
            _ => unreachable!(),
        });
    }
    Fixture::expect_creator_error(3, 3, |_, creator| {
        creator
            .send_request(
                cm::wp_image_description_creator_params_v1::Request::SetTfNamed {
                    tf: WEnum::Unknown(999),
                },
            )
            .unwrap();
    });
    Fixture::expect_creator_error(3, 4, |_, creator| {
        creator
            .send_request(
                cm::wp_image_description_creator_params_v1::Request::SetPrimariesNamed {
                    primaries: WEnum::Unknown(999),
                },
            )
            .unwrap();
    });
}

#[test]
fn information_completion_is_post_dispatch_and_keeps_destroyed_source_record() {
    let mut f = Fixture::new(3);
    let record = matrix_record(&mut f);
    let weak = Arc::downgrade(&record);
    let expected = record.description().generated_icc().unwrap();
    f.server.outputs[0].1 = Some(record.clone());
    let image = f.output_image(0);
    image.get_information(&f.qh(), 1);
    image.destroy();
    f.server.outputs[0].1 = Some(f.server.color.preferred());
    drop(record);
    f.connection.display().sync(&f.qh(), ());
    f.connection.flush().unwrap();
    f.display.dispatch_clients(&mut f.server).unwrap();
    assert_eq!(f.server.color.pending_information.len(), 1);
    assert!(weak.upgrade().is_some());
    // Crucial information is already sent, but the destructor waits until the
    // caller explicitly crosses the safe post-dispatch boundary.
    f.deliver_server_events();
    assert!(matches!(
        f.events.information[&1].as_slice(),
        [InfoEvent::Icc(_)]
    ));
    assert_eq!(read_bytes(&mut f.events.files[0].1), expected.as_bytes());
    f.server.color.flush_pending();
    assert!(f.server.color.pending_information.is_empty());
    assert!(weak.upgrade().is_none());
    f.deliver_server_events();
    assert!(matches!(
        f.events.information[&1].as_slice(),
        [InfoEvent::Icc(_), InfoEvent::Done]
    ));
}
#[test]
fn pending_information_skips_disconnected_clients_and_releases_its_records() {
    let mut f = Fixture::new(3);
    let record = matrix_record(&mut f);
    let weak = Arc::downgrade(&record);
    f.server.outputs[0].1 = Some(record.clone());
    let image = f.output_image(0);
    image.get_information(&f.qh(), 1);
    image.destroy();
    f.server.outputs[0].1 = None;
    drop(record);
    f.connection.flush().unwrap();
    f.display.dispatch_clients(&mut f.server).unwrap();
    assert_eq!(f.server.color.pending_information.len(), 1);
    assert!(weak.upgrade().is_some());
    // Shut down the socket itself: no lingering descriptor copy can keep it
    // connected, and EOF is ready before the serial server dispatch begins.
    f.disconnect_client();
    assert!(f.server.color.pending_information[0].0.client().is_none());
    f.server.color.flush_pending();
    assert!(f.server.color.pending_information.is_empty());
    assert!(weak.upgrade().is_none());
    // A protocol error after information creation also marks a client dead;
    // flushing must not send done into that client's terminal error sequence.
    let mut f = Fixture::new(3);
    let image = f.output_image(0);
    image.get_information(&f.qh(), 1);
    f.manager.create_windows_scrgb(&f.qh(), ());
    f.error("wp_color_manager_v1", 0);
    assert!(f.server.color.pending_information.is_empty());
}

// Observe backend ownership, not Rust proxy references or an elapsed-time guess.
fn owned_objects(
    f: &Fixture,
    interface: &str,
) -> Vec<smithay::reexports::wayland_server::backend::ObjectId> {
    let mut objects = Vec::new();
    f.display
        .handle()
        .backend_handle()
        .with_all_objects_for(f.client.id(), |id| {
            if id.interface().name == interface {
                objects.push(id);
            }
        })
        .unwrap();
    objects
}

// Match Chromium's relevant v1 sequence: allocate, set BT709 primaries, then
// check advertised SRGB support before sending the transfer and create requests.
// The early return locally drops a proxy, with no server-side destroy request.
fn chromium_srgb(f: &Fixture) -> Option<cm::wp_image_description_v1::WpImageDescriptionV1> {
    let creator = f.creator();
    creator.set_primaries_named(Primaries::Srgb);
    if !f.events.tfs.contains(&(TransferFunction::Srgb as u32)) {
        return None;
    }
    creator.set_tf_named(TransferFunction::Srgb);
    Some(creator.create(&f.qh(), ()))
}

#[test]
fn chromium_v1_srgb_repeated_creation_keeps_connection_and_surface_usable() {
    let mut f = Fixture::new(1);
    let (surface, color, native) = f.surface();
    let feedback = f.manager.get_surface_feedback(&surface, &f.qh(), ());
    let output = f.manager.get_output(&f.outputs[0], &f.qh(), ());
    f.pump();
    let expected = SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24);
    // Twice the former creator cap. Each iteration queries ordinary output
    // and preferred information too, then destroys every completed object.
    for attempt in 0..64 {
        let image = chromium_srgb(&f).expect("ordinary v1 SRGB must be expressible");
        let preferred = feedback.get_preferred(&f.qh(), ());
        let monitor = output.get_image_description(&f.qh(), ());
        f.pump();
        let id = f.ready(&image);
        assert_eq!(id, f.ready(&preferred));
        assert_eq!(id, f.ready(&monitor));
        assert_eq!(id, f.server.color.preferred().identity());
        assert!(owned_objects(&f, "wp_image_description_creator_params_v1").is_empty());
        preferred.get_information(&f.qh(), attempt);
        color.set_image_description(&image, RenderIntent::Perceptual);
        image.destroy();
        preferred.destroy();
        monitor.destroy();
        surface.commit();
        f.pump();
        assert!(matches!(
            f.events.information[&attempt].as_slice(),
            [InfoEvent::Icc(_), InfoEvent::Done]
        ));
        assert!(owned_objects(&f, "wp_image_description_v1").is_empty());
        assert!(owned_objects(&f, "wp_image_description_info_v1").is_empty());
        let committed = committed_surface_color(&native);
        assert_eq!(committed.description.unwrap().description(), &expected);
        assert_eq!(committed.revision, 1);
        assert!(f.connection.protocol_error().is_none());
        // Keep this fixture's descriptor use constant too.
        f.events.files.clear();
    }
    color.destroy();
    surface.commit();
    f.pump();
    assert_eq!(committed_surface_color(&native).revision, 2);
    assert!(committed_surface_color(&native).description.is_none());
    let another = f.compositor.create_surface(&f.qh(), ());
    another.commit();
    f.pump();
    assert_eq!(f.server.surfaces.len(), 2);
}

#[test]
fn legacy_srgb_normalizes_to_piecewise_without_aliasing_explicit_gamma22() {
    for version in 1..=3 {
        for primaries in [Primaries::Srgb, Primaries::DisplayP3] {
            let mut f = Fixture::new(version);
            let legacy = f.named(primaries, TransferFunction::Srgb);
            let gamma = f.named(primaries, TransferFunction::Gamma22);
            assert_ne!(f.ready(&legacy), f.ready(&gamma));
            let image: WpImageDescriptionV1 = f
                .client
                .object_from_protocol_id(&f.display.handle(), legacy.id().protocol_id())
                .unwrap();
            let description = image
                .data::<ImageData>()
                .unwrap()
                .record
                .as_ref()
                .unwrap()
                .description();
            let p = if primaries == Primaries::Srgb {
                SdrPrimaries::Srgb
            } else {
                SdrPrimaries::DisplayP3
            };
            assert_eq!(
                description,
                &SdrImageDescription::named(p, SdrTransfer::CompoundPower24)
            );
            // Near black distinguishes the piecewise linear toe from gamma22.
            let toe = description.matrix_trc().decode_trcs()[0]
                .sample(0.02)
                .unwrap();
            assert!((toe - 0.02 / 12.92).abs() < 0.00002);
            assert!((toe - 0.02_f64.powf(2.2)).abs() > 0.001);
            if version >= 2 {
                let explicit = f.named(primaries, TransferFunction::CompoundPower24);
                assert_eq!(f.ready(&legacy), f.ready(&explicit));
            }
        }
    }
}

#[test]
fn creators_follow_wire_ownership_and_live_objects_have_no_fixed_count_quota() {
    let mut f = Fixture::new(1);
    let other: cm::wp_color_manager_v1::WpColorManagerV1 =
        f.registry
            .bind(f.events.globals["wp_color_manager_v1"][0], 1, &f.qh(), ());
    // Dropping local proxies intentionally abandons these creators. It does
    // not complete them, and they must not be silently destroyed by the server.
    for i in 0..64 {
        let manager = if i % 2 == 0 { &f.manager } else { &other };
        let creator = manager.create_parametric_creator(&f.qh(), ());
        creator.set_primaries_named(Primaries::Srgb);
        drop(creator);
        f.pump();
    }
    let weak = f.owned_object_weaks("wp_image_description_creator_params_v1");
    assert_eq!(weak.len(), 64);
    let image = chromium_srgb(&f).unwrap();
    f.pump();
    f.ready(&image);
    image.destroy();
    f.pump();
    assert_eq!(
        owned_objects(&f, "wp_image_description_creator_params_v1").len(),
        64
    );
    // More than the old aggregate cap of tiny, genuinely live output objects.
    let mut outputs = Vec::new();
    for _ in 0..1025 {
        outputs.push(f.manager.get_output(&f.outputs[0], &f.qh(), ()));
        f.pump();
    }
    assert_eq!(
        owned_objects(&f, "wp_color_management_output_v1").len(),
        1025
    );
    for output in outputs {
        output.destroy();
        f.pump();
    }
    assert!(owned_objects(&f, "wp_color_management_output_v1").is_empty());
    assert!(weak.iter().all(|w| w.upgrade().is_some()));
    f.disconnect_client();
    assert!(weak.iter().all(|w| w.upgrade().is_none()));
}

#[test]
fn completed_and_unsupported_creations_release_backend_userdata() {
    for version in 1..=3 {
        let mut f = Fixture::new(version);
        for attempt in 0..64 {
            let creator = f.creator();
            creator.set_primaries_named(Primaries::Srgb);
            creator.set_tf_named(TransferFunction::Srgb);
            let unsupported = attempt % 2 == 0;
            if unsupported {
                creator.set_max_cll(70);
                creator.set_max_fall(60);
            }
            f.pump();
            let creator_data = f.single_owned_object_weak("wp_image_description_creator_params_v1");
            let image = creator.create(&f.qh(), ());
            f.pump();
            assert!(creator_data.upgrade().is_none());
            assert!(owned_objects(&f, "wp_image_description_creator_params_v1").is_empty());
            if unsupported {
                f.assert_failed(&image, 1);
            } else {
                assert_eq!(f.ready(&image), f.server.color.preferred().identity());
            }
            let image_data = f.single_owned_object_weak("wp_image_description_v1");
            image.destroy();
            f.pump();
            assert!(image_data.upgrade().is_none());
            assert!(owned_objects(&f, "wp_image_description_v1").is_empty());
        }
    }
}
