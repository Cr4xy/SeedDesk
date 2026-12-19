//! Exercise the real broker's commit and output routing with an in-process
//! Wayland client. Synthetic clock marks keep verdicts independent of host load.
use super::*;
use crate::application_frames::{FrameObservation, UnmeasuredReason};
use ::wayland_client::{
    protocol as wire, Connection, Dispatch as ClientDispatch, Proxy, QueueHandle,
};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use std::os::unix::process::ExitStatusExt;

use seeddesk_protocol_clients::shell::{seeddesk_inlay_v1, seeddesk_shell_v1};

#[derive(Default)]
struct ClientEvents {
    globals: HashMap<String, u32>,
    callbacks: usize,
}
impl ClientDispatch<wire::wl_registry::WlRegistry, ()> for ClientEvents {
    fn event(
        state: &mut Self,
        _: &wire::wl_registry::WlRegistry,
        event: wire::wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wire::wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            state.globals.insert(interface, name);
        }
    }
}
impl ClientDispatch<wire::wl_callback::WlCallback, bool> for ClientEvents {
    fn event(
        state: &mut Self,
        _: &wire::wl_callback::WlCallback,
        _: wire::wl_callback::Event,
        frame: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *frame {
            state.callbacks += 1;
        }
    }
}
impl ClientDispatch<xdg_surface::XdgSurface, ()> for ClientEvents {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_compositor::WlCompositor);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_surface::WlSurface);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_subcompositor::WlSubcompositor);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_subsurface::WlSubsurface);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_shm::WlShm);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_shm_pool::WlShmPool);
::wayland_client::delegate_noop!(ClientEvents: ignore wire::wl_buffer::WlBuffer);
::wayland_client::delegate_noop!(ClientEvents: ignore xdg_wm_base::XdgWmBase);
::wayland_client::delegate_noop!(ClientEvents: ignore xdg_toplevel::XdgToplevel);
::wayland_client::delegate_noop!(ClientEvents: ignore xdg_positioner::XdgPositioner);
::wayland_client::delegate_noop!(ClientEvents: ignore xdg_popup::XdgPopup);
::wayland_client::delegate_noop!(ClientEvents: ignore seeddesk_shell_v1::SeeddeskShellV1);
::wayland_client::delegate_noop!(ClientEvents: ignore seeddesk_inlay_v1::SeeddeskInlayV1);

struct Fixture {
    display: Display<WaylandState>,
    state: WaylandState,
    connection: Connection,
    queue: ::wayland_client::EventQueue<ClientEvents>,
    events: ClientEvents,
    _loop: EventLoop<'static, Runtime>,
    _xwayland: Option<XWayland>,
    surface: wire::wl_surface::WlSurface,
    compositor: wire::wl_compositor::WlCompositor,
    subcompositor: wire::wl_subcompositor::WlSubcompositor,
    buffer: wire::wl_buffer::WlBuffer,
    registry: wire::wl_registry::WlRegistry,
    shell: xdg_wm_base::XdgWmBase,
    xdg: xdg_surface::XdgSurface,
}

impl Fixture {
    fn new() -> Self {
        Self::with_connection(false)
    }
    fn x11() -> Self {
        Self::with_connection(true)
    }
    fn with_connection(x11: bool) -> Self {
        let display = Display::new().unwrap();
        let event_loop = EventLoop::try_new().unwrap();
        let (sender, _receiver) = channel::channel();
        let state = WaylandState::new(
            display.handle(),
            Arc::new(Mutex::new(HashMap::new())),
            event_loop.handle(),
            DesktopWorker::for_wayland_test(),
            sender,
        )
        .unwrap();
        let (client, xwayland) = if x11 {
            let mut socket = None;
            let prepared = XWayland::prepare_with_launcher(
                1,
                Vec::new(),
                Vec::<(String, String)>::new(),
                Stdio::null(),
                Stdio::null(),
                initialize_x11_frame_clocks,
                |_, descriptors| {
                    socket = Some(UnixStream::from(descriptors.wayland.try_clone_to_owned()?));
                    Ok(smithay::xwayland::XWaylandProcess::new(|| {
                        Ok(std::process::ExitStatus::from_raw(0))
                    }))
                },
            )
            .unwrap();
            let (server, client) = prepared.adopt(&display.handle()).unwrap();
            assert!(client.get_data::<XWaylandClientData>().is_some());
            (socket.unwrap(), Some(server))
        } else {
            let (client, server) = UnixStream::pair().unwrap();
            display
                .handle()
                .insert_client(server, Arc::new(ClientState::default()))
                .unwrap();
            (client, None)
        };
        let connection = Connection::from_socket(client).unwrap();
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let registry = connection.display().get_registry(&qh, ());
        let mut events = ClientEvents::default();
        let mut display = display;
        let mut state = state;
        Self::pump_parts(
            &mut display,
            &mut state,
            &connection,
            &mut queue,
            &mut events,
        );
        let compositor: wire::wl_compositor::WlCompositor =
            registry.bind(events.globals["wl_compositor"], 4, &qh, ());
        let subcompositor = registry.bind(events.globals["wl_subcompositor"], 1, &qh, ());
        let shell: xdg_wm_base::XdgWmBase =
            registry.bind(events.globals["xdg_wm_base"], 1, &qh, ());
        let shm: wire::wl_shm::WlShm = registry.bind(events.globals["wl_shm"], 1, &qh, ());
        let file = tempfile::tempfile().unwrap();
        file.set_len(64 * 64 * 4).unwrap();
        let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 64, 64, 64 * 4, wire::wl_shm::Format::Argb8888, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let xdg = shell.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        surface.commit();
        Self::pump_parts(
            &mut display,
            &mut state,
            &connection,
            &mut queue,
            &mut events,
        );
        let mut fixture = Self {
            display,
            state,
            connection,
            queue,
            events,
            _loop: event_loop,
            _xwayland: xwayland,
            surface,
            compositor,
            subcompositor,
            buffer,
            registry,
            shell,
            xdg,
        };
        let left = Rect {
            x: 0,
            y: 0,
            width: 1000,
            height: 800,
        };
        let right = Rect { x: 1000, ..left };
        fixture.state.desktop_outputs = vec![left, right];
        fixture.state.desktop_output_globals =
            vec![output("left", 60_000), output("right", 144_000)];
        fixture.state.windows[0].rectangle = Rect {
            x: 900,
            y: 100,
            width: 300,
            height: 200,
        };
        fixture.state.windows[0].presentation.shown = true;
        fixture.state.windows[0].awaiting_client_size = false;
        fixture.state.windows[0]
            .shell
            .declare_geometry(fixture.state.windows[0].rectangle);
        fixture.state.windows[0].shell.flush();
        fixture.pump();
        fixture.submit(false);
        fixture.place();
        assert!(fixture.state.windows[0].presented());
        fixture
    }

    /// Stands in for the desktop generation's placement answer: clearing `awaiting_placement` lets
    /// a newly drawn window be shown and routes its surfaces to its display.
    fn place(&mut self) {
        self.state.windows[0].awaiting_placement = false;
        self.state.synchronize_surface_scales();
    }

    fn pump_parts(
        display: &mut Display<WaylandState>,
        state: &mut WaylandState,
        connection: &Connection,
        queue: &mut ::wayland_client::EventQueue<ClientEvents>,
        events: &mut ClientEvents,
    ) {
        // A sync event guarantees bytes to read, with no sleeps or timing oracle.
        connection.display().sync(&queue.handle(), false);
        connection.flush().unwrap();
        display.dispatch_clients(state).unwrap();
        state.source_colors.protocol.flush_pending();
        display.flush_clients().unwrap();
        connection.prepare_read().unwrap().read().unwrap();
        queue.dispatch_pending(events).unwrap();
    }
    fn pump(&mut self) {
        Self::pump_parts(
            &mut self.display,
            &mut self.state,
            &self.connection,
            &mut self.queue,
            &mut self.events,
        );
    }
    fn root(&self) -> WlSurface {
        self.state.windows[0].surface().unwrap()
    }
    fn submit(&mut self, callback: bool) {
        if callback {
            self.surface.frame(&self.queue.handle(), true);
        }
        self.surface.attach(Some(&self.buffer), 0, 0);
        self.surface.damage(0, 0, 64, 64);
        self.surface.commit();
        self.pump();
    }
    fn observe(&self, surface: &WlSurface, at: u64, cpu: Option<u64>) -> FrameObservation {
        self.state.observe_application_frame(
            surface,
            ClientMark {
                at: Duration::from_millis(at),
                cpu_ns: cpu.map(|cpu| cpu * 1_000_000),
            },
            &mut InputTracker::default(),
        )
    }
    fn reset(&self) {
        with_frame_tracker(&self.root(), |tracker| tracker.frames.reset());
    }
    fn create_subsurface(
        &self,
    ) -> (
        wire::wl_surface::WlSurface,
        wire::wl_subsurface::WlSubsurface,
    ) {
        let qh = self.queue.handle();
        let child = self.compositor.create_surface(&qh, ());
        let subsurface = self
            .subcompositor
            .get_subsurface(&child, &self.surface, &qh, ());
        (child, subsurface)
    }
    #[track_caller]
    fn assert_tracker_output(&self, surface: &WlSurface, output_index: Option<usize>) {
        with_frame_tracker(surface, |tracker| {
            assert_eq!(
                tracker.output.as_ref(),
                output_index.map(|index| &self.state.desktop_output_globals[index])
            );
        });
    }
    #[track_caller]
    fn assert_tracker_has_baseline(&self, surface: &WlSurface, output_index: usize) {
        with_frame_tracker(surface, |tracker| {
            assert_eq!(
                tracker.output.as_ref(),
                Some(&self.state.desktop_output_globals[output_index])
            );
            let observation = tracker.frames.frame(
                ClientMark {
                    at: Duration::MAX,
                    cpu_ns: None,
                },
                &mut InputTracker::default(),
            );
            assert_eq!(
                observation.unmeasured,
                Some(UnmeasuredReason::UnavailableClock)
            );
        });
    }
    #[track_caller]
    fn assert_unmeasured(
        &self,
        surface: &WlSurface,
        at: u64,
        cpu: Option<u64>,
        reason: UnmeasuredReason,
    ) {
        assert_eq!(self.observe(surface, at, cpu).unmeasured, Some(reason));
    }
}

fn output(name: &str, refresh: i32) -> Output {
    let output = Output::new(
        name.to_owned(),
        smithay::output::PhysicalProperties {
            size: (0, 0).into(),
            subpixel: smithay::output::Subpixel::Unknown,
            make: "test".to_owned(),
            model: "test".to_owned(),
        },
    );
    output.change_current_state(
        Some(OutputMode {
            size: (1000, 800).into(),
            refresh,
        }),
        None,
        None,
        None,
    );
    output
}

#[test]
fn source_color_commits_invalidate_content_only_after_synchronized_application() {
    use super::wayland_color_management::{committed_surface_color, set_pending_surface_color};
    use seeddesk_core::color::{SdrImageDescription, SdrPrimaries, SdrTransfer};
    let mut fixture = Fixture::new();
    let root = fixture.root();
    let description = fixture
        .state
        .source_colors
        .protocol
        .prepare_description(SdrImageDescription::named(
            SdrPrimaries::DisplayP3,
            SdrTransfer::CompoundPower24,
        ))
        .unwrap();
    let native_commit = |surface: &WlSurface| {
        compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .unwrap()
                .lock()
                .unwrap()
                .current_commit()
        })
    };
    let before = native_commit(&root);
    set_pending_surface_color(&root, Some(description.clone()));
    assert_eq!(committed_surface_color(&root).revision, 0);
    fixture.surface.commit();
    fixture.pump();
    assert_eq!(committed_surface_color(&root).revision, 1);
    assert!(fixture.state.take_source_color_content_change());
    assert!(!fixture.state.take_source_color_content_change());
    assert_eq!(native_commit(&root), before);

    let (child, _subsurface) = fixture.create_subsurface();
    fixture.pump();
    let server_child = compositor::get_children(&root)
        .into_iter()
        .find(|surface| surface.id().protocol_id() == child.id().protocol_id())
        .unwrap();
    set_pending_surface_color(&server_child, Some(description));
    child.commit();
    fixture.pump();
    assert_eq!(committed_surface_color(&server_child).revision, 0);
    assert!(!fixture.state.take_source_color_content_change());
    fixture.surface.commit();
    fixture.pump();
    assert_eq!(committed_surface_color(&server_child).revision, 1);
    assert!(fixture.state.take_source_color_content_change());
    assert_eq!(native_commit(&root), before);

    set_pending_surface_color(&server_child, None);
    child.commit();
    fixture.pump();
    assert!(committed_surface_color(&server_child).description.is_some());
    assert!(!fixture.state.take_source_color_content_change());
    fixture.surface.commit();
    fixture.pump();
    assert!(committed_surface_color(&server_child).description.is_none());
    assert_eq!(committed_surface_color(&server_child).revision, 2);
    assert!(fixture.state.take_source_color_content_change());
    assert_eq!(native_commit(&root), before);
}

#[test]
fn application_frame_commits_acquire_the_routed_deadline_without_callbacks() {
    let mut fixture = Fixture::new();
    let root = fixture.root();
    // A window that has just drawn is held from the screen, and from the
    // frame clock with it, until the desktop places it; the first commit
    // after that is where its clock begins.
    fixture.submit(false);
    assert_eq!(pending_frame_callbacks(&root), 0);
    // The real wl_surface.commit path must have installed the selected output
    // and a baseline even though no callback has ever been requested or sent.
    fixture.assert_tracker_has_baseline(&root, 1);
    for callback in [false, true] {
        fixture.submit(callback);
        assert_eq!(pending_frame_callbacks(&root), u64::from(callback));
        fixture.reset();
        fixture.assert_unmeasured(&root, 0, Some(0), UnmeasuredReason::NoPriorFrame);
        let observed = fixture.observe(&root, 14, Some(14));
        assert_eq!(
            observed.work,
            Some((Duration::from_millis(14), Duration::from_nanos(6_944_444)))
        );
        assert!(observed.late());
        assert_eq!(observed.pacing_periods, Some(2));
    }
    // Observation must neither add nor consume callbacks.
    assert_eq!(fixture.events.callbacks, 0);
    assert_eq!(pending_frame_callbacks(&root), 1);
    send_frames_surface_tree(
        &root,
        &fixture.state.desktop_output_globals[1],
        Duration::from_secs(1),
        Some(Duration::ZERO),
        |_, _| None,
    );
    fixture.pump();
    assert_eq!(pending_frame_callbacks(&root), 0);
    assert_eq!(fixture.events.callbacks, 1);
}

#[test]
fn application_frame_routing_tracks_output_refresh_visibility_and_idle_changes() {
    let mut fixture = Fixture::new();
    let root = fixture.root();
    fixture.reset();
    fixture.observe(&root, 0, Some(0));
    // Move to the 60 Hz side. Its current window snapshot and frame observer
    // must agree; no callback delivery is needed to switch the deadline.
    fixture.state.windows[0].rectangle.x = 100;
    fixture.state.synchronize_surface_scales();
    assert_eq!(
        fixture.state.window_snapshots()[0].callback_output.as_ref(),
        fixture.state.application_frame_output(&root)
    );
    fixture.assert_unmeasured(&root, 14, Some(14), UnmeasuredReason::NoPriorFrame);
    assert!(!fixture.observe(&root, 28, Some(28)).late());
    fixture.state.desktop_output_globals[0].change_current_state(
        Some(OutputMode {
            size: (1000, 800).into(),
            refresh: 144_000,
        }),
        None,
        None,
        None,
    );
    fixture.assert_unmeasured(&root, 42, Some(42), UnmeasuredReason::NoPriorFrame);
    assert!(fixture.observe(&root, 56, Some(56)).late());
    // Hidden without a single intervening commit, then shown again.
    fixture.state.windows[0].presentation.shown = false;
    fixture.state.synchronize_surface_scales();
    assert_eq!(fixture.state.application_frame_output(&root), None);
    fixture.state.windows[0].presentation.shown = true;
    fixture.state.synchronize_surface_scales();
    fixture.assert_unmeasured(&root, 70, Some(70), UnmeasuredReason::NoPriorFrame);
    fixture.assert_unmeasured(&root, 60_070, Some(83), UnmeasuredReason::IdleSpan);
    fixture.assert_unmeasured(&root, 60_084, None, UnmeasuredReason::UnavailableClock);
    // Off-output trees use the existing callback liveness fallback.
    fixture.state.windows[0].rectangle.x = 4000;
    assert_eq!(
        fixture.state.window_snapshots()[0].callback_output.as_ref(),
        fixture.state.application_frame_output(&root)
    );
    assert_eq!(
        fixture.state.application_frame_output(&root),
        Some(&fixture.state.desktop_output_globals[0])
    );
    // Both now have the same Hz; changing output identity still resets.
    fixture.state.windows[0].rectangle.x = 1100;
    fixture.assert_unmeasured(&root, 60_098, Some(97), UnmeasuredReason::NoPriorFrame);
    assert!(fixture.observe(&root, 60_112, Some(111)).late());
    // Remove the selected output, preserving the other output's real handle.
    fixture.state.desktop_outputs.pop();
    fixture.state.desktop_output_globals.pop();
    fixture.state.synchronize_surface_scales();
    fixture.assert_unmeasured(&root, 60_126, Some(125), UnmeasuredReason::NoPriorFrame);
    fixture.state.desktop_outputs.clear();
    fixture.state.desktop_output_globals.clear();
    fixture.state.synchronize_surface_scales();
    fixture.assert_unmeasured(&root, 60_140, Some(139), UnmeasuredReason::NoDeadline);
}

#[test]
fn application_frames_on_new_subsurfaces_share_their_window_clock_and_baseline() {
    let mut fixture = Fixture::new();
    let (child, subsurface) = fixture.create_subsurface();
    subsurface.set_position(-1000, 0); // child's own bounds are on the other output
    subsurface.set_desync();
    fixture.pump();
    fixture.reset();
    child.attach(Some(&fixture.buffer), 0, 0);
    child.commit();
    fixture.pump();
    // A real child commit uses the root tracker; no child callback is present.
    fixture.assert_tracker_has_baseline(&fixture.root(), 1);
    assert_eq!(fixture.events.callbacks, 0);
}

#[test]
fn application_frame_unmap_drops_the_old_baseline_before_remapping() {
    let mut fixture = Fixture::new();
    let root = fixture.root();
    fixture.surface.attach(None, 0, 0);
    fixture.surface.commit();
    fixture.pump();
    assert!(!fixture.state.windows[0].mapped);
    fixture.assert_tracker_output(&root, None);
    // Reconfigure through the ordinary initial-commit handshake after unmap.
    fixture.surface.commit();
    fixture.pump();
    fixture.state.windows[0].shell.flush();
    fixture.pump();
    fixture.submit(false);
    fixture.place();
    assert!(fixture.state.windows[0].mapped);
    fixture.assert_tracker_output(&root, Some(1));
}

#[test]
fn application_frame_popups_inherit_the_window_and_inlays_use_their_placement() {
    let mut fixture = Fixture::new();
    let qh = fixture.queue.handle();
    let surface = fixture.compositor.create_surface(&qh, ());
    let popup_xdg = fixture.shell.get_xdg_surface(&surface, &qh, ());
    let positioner = fixture.shell.create_positioner(&qh, ());
    positioner.set_size(64, 64);
    positioner.set_anchor_rect(-500, 0, 1, 1);
    let _popup = popup_xdg.get_popup(Some(&fixture.xdg), &positioner, &qh, ());
    surface.commit();
    fixture.pump();
    surface.attach(Some(&fixture.buffer), 0, 0);
    surface.commit();
    fixture.pump();
    let popup = fixture.state.window_snapshots()[0].popups[0]
        .surface
        .clone();
    assert_eq!(
        fixture.state.application_frame_output(&popup),
        fixture.state.application_frame_output(&fixture.root())
    );
    fixture.assert_tracker_output(&popup, Some(1));
    with_frame_tracker(&popup, |tracker| tracker.frames.reset());
    fixture.observe(&popup, 0, Some(0));
    assert!(fixture.observe(&popup, 14, Some(14)).late());

    let shell: seeddesk_shell_v1::SeeddeskShellV1 =
        fixture
            .registry
            .bind(fixture.events.globals["seeddesk_shell_v1"], 1, &qh, ());
    let inlay_surface = fixture.compositor.create_surface(&qh, ());
    let _inlay = shell.get_inlay(&inlay_surface, "test-icon".to_owned(), &qh, ());
    fixture.pump();
    fixture.state.inlays[0].placement = Some(Rect {
        x: 100,
        y: 100,
        width: 64,
        height: 64,
    });
    inlay_surface.attach(Some(&fixture.buffer), 0, 0);
    inlay_surface.commit();
    fixture.pump();
    let inlay = fixture.state.inlays[0].surface.clone();
    fixture.assert_tracker_output(&inlay, Some(0));
    with_frame_tracker(&inlay, |tracker| tracker.frames.reset());
    fixture.observe(&inlay, 0, Some(0));
    assert!(!fixture.observe(&inlay, 14, Some(14)).late());
    fixture.state.inlays[0].placement = None;
    fixture.state.synchronize_surface_scales();
    fixture.assert_unmeasured(&inlay, 28, Some(28), UnmeasuredReason::NoDeadline);
    assert_eq!(fixture.events.callbacks, 0);
}

#[test]
fn genuine_xwayland_connections_record_frames_and_share_only_their_own_input() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(directory.path());
    let mut first = Fixture::x11();
    let second = Fixture::x11();
    let root = first.root();
    let other_root = second.root();
    let client = root.client().unwrap();
    assert!(client.get_data::<ClientState>().is_none());
    let clocks = connection_frame_clocks(&client).unwrap();
    let other_client = other_root.client().unwrap();
    assert!(!std::ptr::eq(
        clocks,
        connection_frame_clocks(&other_client).unwrap()
    ));
    assert!(matches!(
        clocks.lock().unwrap().main_thread,
        MainThreadClock::Unavailable
    ));

    // A second surface from this real Xwayland connection inherits the same
    // one input tracker. Its role need not be another top-level window.
    let (child, subsurface) = first.create_subsurface();
    subsurface.set_desync();
    first.pump();
    child.attach(Some(&first.buffer), 0, 0);
    child.commit();
    first.submit(false);
    let child_surface = client
        .object_from_protocol_id::<WlSurface>(&first.state.display_handle, child.id().protocol_id())
        .unwrap();
    let child_client = child_surface.client().unwrap();
    assert!(std::ptr::eq(
        clocks,
        connection_frame_clocks(&child_client).unwrap()
    ));
    note_input_delivered(&root, InputKind::Discrete);
    clock.advance(Duration::from_millis(14));
    let mut tracker = clocks.lock().unwrap();
    let observation = first.state.observe_application_frame(
        &child_surface,
        ClientMark {
            at: frame_clock_now(),
            cpu_ns: None,
        },
        &mut tracker.input,
    );
    assert_eq!(
        observation.unmeasured,
        Some(UnmeasuredReason::UnavailableClock)
    );
    assert!(observation.work.is_none());
    assert!(matches!(
        observation.response,
        Some(crate::application_frames::InputResponse::Answered { slow: false, .. })
    ));
    assert!(observation.pacing_periods.is_some());
    let other = second.state.observe_application_frame(
        &other_root,
        ClientMark {
            at: frame_clock_now(),
            cpu_ns: None,
        },
        &mut connection_frame_clocks(&other_client)
            .unwrap()
            .lock()
            .unwrap()
            .input,
    );
    assert!(
        other.response.is_none(),
        "another server does not answer this input"
    );
    drop(tracker);

    first.state.windows[0].application = Some("x11-clock-test".into());
    let _ = performance::recorder().take();
    first.submit(false);
    let report = performance::recorder().take().report();
    let recorded = &report.application_frames["x11-clock-test"];
    assert_eq!(recorded.frames, 1);
    assert_eq!(recorded.measured_frames, 0);
    assert_eq!(recorded.unmeasured.as_ref().unwrap().unavailable_clock, 1);
}

#[test]
fn compositor_does_not_advertise_client_scene_manager() {
    let fixture = Fixture::new();
    assert!(
        !fixture
            .events
            .globals
            .contains_key("seeddesk_scene_manager_v1"),
        "compositor must not advertise seeddesk_scene_manager_v1"
    );
}
