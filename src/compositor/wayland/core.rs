use super::*;
use smithay::wayland::input_method::InputMethodSeat;

/// Pairs each Wayland-dispatched event with its requesting client so spamming clients are
/// disconnected rather than failing the shared generation; uncharged events (`Self::push`) must be
/// bounded separately.
#[derive(Default)]
pub(super) struct PendingClientEvents(Vec<PendingClientEvent>);

pub(super) struct PendingClientEvent {
    pub(super) event: DesktopEvent,
    pub(super) requester: Option<ClientId>,
}

impl PendingClientEvents {
    /// Uncharged events only: use strictly for broker-originated notices, 1:1 replies to charged
    /// requests/generation actions, or coalesced payload-free notices
    /// (`QueuedEvent::coalesces_with`); client-repeatable events must use `push_from`.
    pub(super) fn push(&mut self, event: DesktopEvent) {
        self.push_from(None, event);
    }

    /// Notes what the request of the connection `requester` produced,
    /// charged to it. `None` is a request whose connection is already gone.
    pub(super) fn push_from(&mut self, requester: Option<ClientId>, event: DesktopEvent) {
        self.0.push(PendingClientEvent { event, requester });
    }

    pub(super) fn take(&mut self) -> Vec<PendingClientEvent> {
        std::mem::take(&mut self.0)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The collected events without their charges.
    #[cfg(test)]
    pub(super) fn take_events(&mut self) -> Vec<DesktopEvent> {
        self.take()
            .into_iter()
            .map(|pending| pending.event)
            .collect()
    }

    #[cfg(test)]
    pub(super) fn events(&self) -> impl Iterator<Item = &DesktopEvent> {
        self.0.iter().map(|pending| &pending.event)
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

enum PointerTarget {
    Client(WlSurface, SmithayPoint<f64, Logical>),
    DesktopWindow(u64),
    None,
}

impl WaylandState {
    /// Returns live, actually presented native inhibitors aggregated by kernel-verified launch
    /// identity; unmapped or hidden surfaces stay live protocol objects without holding off idle
    /// policy, as Wayland requires.
    fn native_idle_inhibitors(&self) -> Vec<ApplicationIdleInhibitor> {
        if self.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            return Vec::new();
        }
        // Key by immutable window index rather than Wayland objects; walk each tree once, checking
        // the exact inhibiting surface's presentation rather than only its root's visibility.
        let mut targets: HashMap<usize, (WlSurface, Vec<WlSurface>)> = HashMap::new();
        for inhibitor in &self.idle_inhibiting_surfaces {
            if inhibitor.surface.alive() {
                let root = root_surface(&inhibitor.surface);
                let Some(index) = self
                    .windows
                    .iter()
                    .position(|window| window.draws(&root) && window.presented())
                else {
                    continue;
                };
                targets
                    .entry(index)
                    .or_insert_with(|| (root, Vec::new()))
                    .1
                    .push(inhibitor.surface.clone());
            }
        }
        let mut visible = Vec::new();
        for (index, (root, targets)) in targets {
            let window = &self.windows[index];
            let placement = window.placement();
            let crop = window.content_picture().map(|picture| {
                let rectangle = Rect {
                    x: picture.x.floor() as i32,
                    y: picture.y.floor() as i32,
                    width: (picture.x + picture.width).ceil() as i32 - picture.x.floor() as i32,
                    height: (picture.y + picture.height).ceil() as i32 - picture.y.floor() as i32,
                };
                logical_intersection(rectangle, picture.viewport)
            });
            let covers = self.windows[index + 1..]
                .iter()
                .filter(|window| window.presented())
                .map(|window| window.rectangle)
                .collect::<Vec<_>>();
            compositor::with_surface_tree_downward(
                &root,
                SmithayPoint::<i32, Logical>::default(),
                |_, states, offset| {
                    let view = states
                        .data_map
                        .get::<RendererSurfaceStateUserData>()
                        .and_then(|data| data.lock().ok().and_then(|state| state.view()));
                    match view {
                        Some(view) => {
                            compositor::TraversalAction::DoChildren(*offset + view.offset)
                        }
                        None => compositor::TraversalAction::SkipChildren,
                    }
                },
                |surface, states, offset| {
                    if !targets.contains(surface) {
                        return;
                    }
                    let view = states
                        .data_map
                        .get::<RendererSurfaceStateUserData>()
                        .and_then(|data| data.lock().ok().and_then(|state| state.view()));
                    let Some(view) = view else {
                        return;
                    };
                    let drawn = placement
                        .covering_rectangle(SmithayRectangle::new(*offset + view.offset, view.dst));
                    let drawn = match crop {
                        Some(Some(crop)) => logical_intersection(drawn, crop),
                        Some(None) => None,
                        None => Some(drawn),
                    };
                    if drawn.is_some_and(|drawn| {
                        self.desktop_outputs.iter().copied().any(|output| {
                            logical_intersection(drawn, output)
                                .is_some_and(|area| !rectangle_is_fully_covered(area, &covers))
                        })
                    }) {
                        visible.push(surface.clone());
                    }
                },
                |_, _, _| true,
            );
        }
        let mut counts: BTreeMap<Option<String>, u32> = BTreeMap::new();
        for inhibitor in self
            .idle_inhibiting_surfaces
            .iter()
            .filter(|inhibitor| visible.contains(&inhibitor.surface))
        {
            let application_id = inhibitor
                .application
                .as_ref()
                .map(|identity| identity.application_id.clone());
            let count = counts.entry(application_id).or_default();
            *count = count
                .saturating_add(inhibitor.count)
                .min(MAX_IDLE_INHIBITORS_PER_APPLICATION);
        }
        counts
            .into_iter()
            .filter_map(|(application_id, count)| {
                (count > 0).then_some(ApplicationIdleInhibitor {
                    application_id,
                    count,
                })
            })
            .collect()
    }

    pub(super) fn idle_inhibitors(&self) -> Vec<ApplicationIdleInhibitor> {
        let mut counts: BTreeMap<Option<String>, u32> = BTreeMap::new();
        for inhibitor in self
            .native_idle_inhibitors()
            .into_iter()
            .chain(self.dbus_idle_inhibitors.iter().cloned())
        {
            let count = counts.entry(inhibitor.application_id).or_default();
            *count = count
                .saturating_add(inhibitor.count)
                .min(MAX_IDLE_INHIBITORS_PER_APPLICATION);
        }
        counts
            .into_iter()
            .filter_map(|(application_id, count)| {
                (count > 0).then_some(ApplicationIdleInhibitor {
                    application_id,
                    count,
                })
            })
            .collect()
    }

    pub(super) fn new(
        display_handle: DisplayHandle,
        client_backpressure: Arc<WaylandClientRegistry>,
        loop_handle: LoopHandle<'static, Runtime>,
        desktop: DesktopWorker,
        clipboard_capture_sender: channel::Sender<FinishedClipboardCapture>,
    ) -> Result<Self> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "SeedDesk");
        // Made here rather than in the record below, because every X server's
        // own surface-serial table is a copy of this one and the record states
        // both from it.
        let xwayland_shell = XWaylandShellState::new::<Self>(&display_handle);
        let policy = &desktop.manifest.policy.keyboard;
        let (repeat_delay, repeat_rate) = wayland_repeat_info(policy.repeat)?;
        let keyboard = seat
            .add_keyboard(
                XkbConfig {
                    rules: &policy.rules,
                    model: &policy.model,
                    layout: &policy.layout,
                    variant: &policy.variant,
                    options: Some(policy.options.clone()),
                },
                repeat_delay,
                repeat_rate,
            )
            .context("initialize Wayland keyboard keymap")?;
        let pointer = seat.add_pointer();
        let touch = seat.add_touch();
        let physical_activity = Arc::new(PhysicalActivity::default());
        let presentation =
            PresentationState::new::<Self>(&display_handle, libc::CLOCK_MONOTONIC as u32);
        info!(event = "presentation_global_published", clock = "monotonic");
        let desktop_keyboard = crate::desktop_protocol::DesktopKeyboard {
            epoch: 1,
            map_epoch: 1,
            policy: Some(policy.clone()),
            ..Default::default()
        };
        let mut state = Self {
            desktop_keyboard,
            desktop_input_routing: crate::desktop_protocol::DesktopInputRouting::default(),
            _tablet_manager: smithay::wayland::tablet_manager::TabletManagerState::new::<Self>(
                &display_handle,
            ),
            tablet_cursor_tool: None,
            tablet_cursor_images: BTreeMap::new(),
            physical_activity,
            keyboard_led_sender: None,
            compositor: CompositorState::new::<Self>(&display_handle),
            shm: ShmState::new::<Self>(&display_handle, Vec::new()),
            _output_manager: OutputManagerState::new_with_xdg_output::<Self>(&display_handle),
            source_colors: wayland_color_integration::NativeColorDescriptions::new()?,
            _viewporter: ViewporterState::new::<Self>(&display_handle),
            _fractional_scale: FractionalScaleManagerState::new::<Self>(&display_handle),
            _presentation: presentation,
            _content_type: ContentTypeState::new::<Self>(&display_handle),
            _tearing_control: display_handle
                .create_global::<Self, WpTearingControlManagerV1, _>(TEARING_CONTROL_VERSION, ()),
            _idle_inhibit: IdleInhibitManagerState::new::<Self>(&display_handle),
            idle_inhibiting_surfaces: Vec::new(),
            dbus_idle_inhibitors: Vec::new(),
            idle_inhibitors_changed: false,
            announced_idle_inhibitors: None,
            xdg_shell: XdgShellState::new::<Self>(&display_handle),
            _xdg_exporter: display_handle.create_global::<Self, ZxdgExporterV2, _>(1, ()),
            exported_parent_handles: Vec::new(),
            _xdg_importer: display_handle.create_global::<Self, ZxdgImporterV2, _>(1, ()),
            _xdg_dialog: XdgDialogState::new::<Self>(&display_handle),
            imported_parents: Vec::new(),
            foreign_parent_bindings: Vec::new(),
            _xdg_decoration: XdgDecorationState::new::<Self>(&display_handle),
            _xdg_toplevel_drag_manager: display_handle
                .create_global::<Self, XdgToplevelDragManagerV1, _>(1, ()),
            toplevel_drags: Vec::new(),
            dmabuf: DmabufState::new(),
            dmabuf_global: None,
            x_dmabuf_global: None,
            #[cfg(test)]
            imports_every_dmabuf: false,
            #[cfg(test)]
            forget_controlled_popup_runs: 0,
            dmabuf_device: None,
            dmabuf_offer: None,
            explicit_sync: None,
            explicit_sync_fallback_workers: Arc::new(AtomicUsize::new(0)),
            descriptor_accounts: DescriptorAccounts::new(DescriptorLimits::for_table(
                seeddesk_core::descriptor_limit::BROKER_SOFT_LIMIT,
            )),
            pending_dmabuf_imports: Vec::new(),
            xwayland_shell_servers: HashMap::new(),
            xwayland_shell_server: None,
            xwayland_shell_unattributed: xwayland_shell.clone(),
            xwayland_shell,
            // Every client may offer the shell a surface; what the shell does
            // with the offer is the generation's business alone.
            _shell: display_handle.create_global::<Self, SeeddeskShellV1, _>(1, ()),
            retained_scene_history:
                crate::compositor::rendering::daemon_host::RetainedSceneStreamHistory::default(),
            xwayland: Vec::new(),
            clipboard_offer: None,
            clipboard_revision: 0,
            clipboard_client_source: None,
            transfer_receives: TransferReceives::default(),
            clipboard_intent: 0,
            clipboard_picture_job: 0,
            clipboard_picture_remember: false,
            clipboard_history: ClipboardHistory::default(),
            clipboard_capture_sender,
            clipboard_spool_directory: PathBuf::new(),
            clipboard_capture_workers: ClipboardCaptureWorkers::default(),
            clipboard_derived: DerivedClipboard::default(),
            pending_clipboard_conversions: Vec::new(),
            clipboard_focus: None,
            loop_handle,
            _window_menu_manager: display_handle
                .create_global::<Self, WindowMenuManager, _>(WINDOW_MENU_PROTOCOL_VERSION, ()),
            window_menus: Vec::new(),
            _press_trigger_manager: display_handle
                .create_global::<Self, PressTriggerManager, _>(PRESS_TRIGGER_PROTOCOL_VERSION, ()),
            press_triggers: Vec::new(),
            _host_card_manager: display_handle
                .create_global::<Self, HostCardManager, _>(HOST_CARD_PROTOCOL_VERSION, ()),
            host_cards: Vec::new(),
            _hosted_content_manager: display_handle
                .create_global::<Self, wayland_hosted_content::HostedContentManager, _>(
                    wayland_hosted_content::HOSTED_CONTENT_PROTOCOL_VERSION,
                    (),
                ),
            hosted_contents: Vec::new(),
            recent_user_intents: VecDeque::new(),
            xdg_activation: XdgActivationState::new::<Self>(&display_handle),
            activation_grants: VecDeque::new(),
            _application_performance_manager: display_handle
                .create_global::<Self, ApplicationPerformanceManager, _>(
                    APPLICATION_PERFORMANCE_PROTOCOL_VERSION,
                    (),
                ),
            application_process_roles: BTreeMap::new(),
            _widget_inspector_manager: display_handle
                .create_global::<Self, WidgetInspectorManager, _>(
                    WIDGET_INSPECTOR_PROTOCOL_VERSION,
                    (),
                ),
            widget_inspectors: Vec::new(),
            pointer_assist: pointer_assist::AssistedPointer::default(),
            target_geometry_provider: None,
            last_target_geometry: None,
            active_desktop_pick: None,
            window_sessions: Vec::new(),
            pending_app_calls: Vec::new(),
            next_app_call_query: 1,
            window_input_in_progress: Vec::new(),
            confirmed_window_popups: Vec::new(),
            window_popup_origins: Vec::new(),
            window_launch_origins: BTreeMap::new(),
            window_device_pool: Vec::new(),
            window_keyboard_focus: Vec::new(),
            window_pointer_focus: Vec::new(),
            keyboard_repeat: (repeat_delay, repeat_rate),
            next_widget_pick_id: 1,
            pending_client_events: PendingClientEvents::default(),
            window_probes: Vec::new(),
            seat_state,
            data_device: DataDeviceState::new::<Self>(&display_handle),
            // Primary selection remains a non-goal, so neither data-control
            // protocol offers it.
            data_control: smithay::wayland::selection::ext_data_control::DataControlState::new::<
                Self,
                _,
            >(&display_handle, None, |_| true),
            wlr_data_control: smithay::wayland::selection::wlr_data_control::DataControlState::new::<
                Self,
                _,
            >(&display_handle, None, |_| true),
            client_dnd_icon: None,
            client_cursor_surface: None,
            active_drag: None,
            next_drag_id: 1,
            drag_start_pointer: false,
            x_drag_bridges_requested: false,
            data_source_uses: Vec::new(),
            offered_mime_names: HashMap::new(),
            seat,
            keyboard,
            pointer,
            touch,
            _cursor_shape_manager: CursorShapeManagerState::new::<Self>(&display_handle),
            _pointer_constraints: PointerConstraintsState::new::<Self>(&display_handle),
            _relative_pointer: RelativePointerManagerState::new::<Self>(&display_handle),
            _pointer_gestures: PointerGesturesState::new::<Self>(&display_handle),
            input_method: wayland_input_method::InputMethodGlobals::new(&display_handle),
            keyboard_delivery: wayland_keyboard_delivery::KeyboardDeliveryObjects::new(
                &display_handle,
            ),
            // Made here rather than beside the thread that writes it, because
            // granting a constraint is Wayland work and the grant has to reach
            // the same pointer the mouse thread and the renderer share.
            physical_pointer: Arc::new(SharedPointer::new(Vec::new())),
            pointer_constraints_asked: false,
            granted_pointer_constraint: None,
            pointer_cursor: PointerCursor::Default,
            pointer_cursor_changed: false,
            last_pointer_delivery: None,
            pending_pointer_motion: None,
            pending_relative_pointer_motion: None,
            pressed_pointer_buttons: Vec::new(),
            held_pointer_presses: HeldPointerPresses::default(),
            pressed_pointer_origin: None,
            modal_pointer_buttons: Vec::new(),
            triggered_pointer_buttons: Vec::new(),
            pointer_swipe_routed: None,
            pointer_pinch_routed: None,
            windows: Vec::new(),
            popups: PopupManager::default(),
            physical_popup_grab: None,
            inlays: Vec::new(),
            inlays_changed: false,
            windows_changed: false,
            next_window_id: 1,
            client_connections: HashMap::new(),
            next_client_connection: 1,
            next_inlay_id: 1,
            layer_shell: wayland_layer_shell::create_layer_shell(&display_handle),
            focused_layer_surface: None,
            window_lists: {
                wayland_window_lists::create_window_list_globals(&display_handle);
                wayland_window_lists::WindowLists::default()
            },
            desktop_tools: wayland_desktop_tools::DesktopTools::default(),
            open_path_links: Vec::new(),
            open_path_links_changed: false,
            screen_copies: {
                wayland_screen_copy::create_screen_copy_globals(&display_handle);
                wayland_screen_copy::ScreenCopies::default()
            },
            focused_window: None,
            retained_input: Default::default(),
            state_revision: 0,
            desktop,
            desktop_error: None,
            desktop_failure_shape: None,
            pointer_positions: PointerPositions::default(),
            desktop_captures: Vec::new(),
            desktop_service_sockets: Vec::new(),
            desktop_application_session_control: ApplicationSessionControl::default(),
            desktop_power: crate::desktop_protocol::PowerState::default(),
            world_control_impulses: Default::default(),
            desktop_outputs: Vec::new(),
            desktop_displays: Vec::new(),
            desktop_disabled_displays: Vec::new(),
            desktop_display_change: DisplayChange::Idle,
            desktop_prepared_executables: Vec::new(),
            desktop_background_work_unavailable: None,
            desktop_output_globals: Vec::new(),
            desktop_appearance: DesktopAppearance::default(),
            presentation_tracks: Default::default(),
            cursor_swing: Default::default(),
            cursor_fun: Default::default(),
            cursor_companion: Default::default(),
            desktop_scene: Vec::new(),
            desktop_scene_rasters: Vec::new(),
            desktop_scene_id: composition_identity(&[], &[]),
            desktop_scene_revision: 0,
            desktop_foreground_revision: 0,
            desktop_overlay_revision: 0,
            desktop_capture_scene: Vec::new(),
            desktop_capture_scene_rasters: Vec::new(),
            desktop_capture_scene_id: composition_identity(&[], &[]),
            desktop_capture_scene_revision: 0,
            desktop_capture_scene_plane: ScenePlane::Chrome,
            desktop_background: Vec::new(),
            desktop_background_rasters: Vec::new(),
            desktop_background_id: composition_identity(&[], &[]),
            desktop_background_revision: 0,
            desktop_unmagnified_revision: 0,
            desktop_repository_catalog_id: String::new(),
            desktop_theme_access: None,
            desktop_persistent_state: serde_json::Value::Null,
            pending_application_placements: VecDeque::new(),
            pending_launch_timings: VecDeque::new(),
            pending_move_request: None,
            pending_window_state_requests: Vec::new(),
            intercepted_keys: HashMap::new(),
            keyboard_hold: keyboard_hold::KeyboardHoldQueue::default(),
            claimed_pointer_buttons: Vec::new(),
            pointer_hold: None,
            claimed_swipe_fingers: Vec::new(),
            desktop_swipe: false,
            pointer_borrowed: false,
            input_access: crate::desktop_protocol::InputAccess::default(),
            sticky_modifiers: StickyModifiers::default(),
            kept_pointer_click: None,
            redraw_requested: RedrawRequest::Nothing,
            display_handle,
            client_backpressure,
        };
        state.refresh_keyboard_group_count();
        Ok(state)
    }

    pub(super) fn queue_application(&mut self, placement: ApplicationPlacement) {
        self.pending_application_placements.push_back(placement);
    }

    pub(super) fn begin_launch_timing(
        &mut self,
        application_id: &str,
        measurement_key: &str,
        launch_pid: u32,
        requested: Instant,
    ) {
        if let Some((key, waited)) = begin_launch_timing(
            &mut self.pending_launch_timings,
            application_id,
            measurement_key,
            launch_pid,
            requested,
        ) {
            record_launch_wait(&key, "lost", waited);
        }
    }

    /// Marks when a launch first connects to the display server (startup/toolkit init). For X11
    /// launches held in `PendingLaunch` until Xwayland is ready, this wait includes X server
    /// startup.
    pub(super) fn note_launch_connected(&mut self, identity: &ApplicationConnectionIdentity) {
        if let Some((application_id, waited)) =
            launch_connected(&mut self.pending_launch_timings, identity.launch_pid)
        {
            record_launch_wait(&application_id, "process", waited);
        }
    }

    /// Records first content, at the same mapping boundary that lets the
    /// generation replace its placeholder. This is not display presentation.
    fn note_launch_drawn(&mut self, application_id: &str, launch_pid: u32) {
        if let Some((application_id, waited)) =
            launch_drawn(&mut self.pending_launch_timings, application_id, launch_pid)
        {
            record_launch_wait(&application_id, "window", waited);
        }
    }

    /// Drops a launch that ended without ever drawing, so its entry never
    /// becomes the one a later window of the same program is timed against.
    pub(super) fn forget_launch_timing(&mut self, launch_pid: u32) {
        if let Some((key, waited)) = launch_ended(&mut self.pending_launch_timings, launch_pid) {
            record_launch_wait(&key, "ended", waited);
        }
    }

    fn take_application_placement(
        &mut self,
        application: Option<&ApplicationConnectionIdentity>,
    ) -> ApplicationPlacement {
        let matched_launch = application.is_some_and(|application| {
            self.pending_application_placements.iter().any(|placement| {
                placement.application.as_deref() == Some(&application.application_id)
                    && placement.launch_pid == Some(application.launch_pid)
            })
        });
        let placement =
            take_application_placement(&mut self.pending_application_placements, application);
        // A launch allowed both protocols one rectangle, not one per
        // protocol. If its first window chose Wayland, its private X server
        // must treat any later X11 window as an additional window.
        if matched_launch {
            if let Some(application) = application {
                if let Some(instance) = self
                    .xwayland
                    .iter_mut()
                    .find(|instance| instance.launch_pid == Some(application.launch_pid))
                {
                    instance.placement = None;
                }
            }
        }
        placement
    }

    /// Drops the oldest queued placement belonging to one application, for a
    /// window that was placed by some other route.
    pub(super) fn discard_queued_application(
        &mut self,
        application_id: Option<&str>,
        launch_pid: Option<u32>,
    ) {
        discard_application_placement(
            &mut self.pending_application_placements,
            application_id,
            launch_pid,
        );
    }

    pub(super) fn take_redraw_request(&mut self) -> RedrawRequest {
        self.redraw_requested.take()
    }

    /// Returns `None` if `root`'s window is unknown; unions the full surface tree and overlays
    /// rather than only the window rect because client shadows and same-cycle menus/overlays can
    /// extend past window bounds.
    pub(super) fn commit_damage(&self, root: &WlSurface) -> Option<Rect> {
        let window = self.windows.iter().find(|window| window.draws(root))?;
        let placement = window.placement();
        let surface = window.surface()?;
        // Measured in the surface's own coordinates and shown through the
        // window's placement, which is the identity for every ordinary window
        // and the scale a fitted picture is drawn at for the rest.
        let damage = self
            .window_overlays(window)
            .into_iter()
            .map(|(overlay, offset)| {
                placement.covering_rectangle(bbox_from_surface_tree(&overlay, offset))
            })
            .fold(
                placement.covering_rectangle(bbox_from_surface_tree(&surface, (0, 0))),
                union_rect,
            );
        Some(union_rect(damage, window.rectangle))
    }

    /// Resolves the canonical window and records its client's state request without mutating or
    /// refusing live-window requests; windows without committed content keep their two initial
    /// presentation requests until mapping.
    fn record_window_state_request(
        &mut self,
        surface: &ToplevelSurface,
        request: WindowStateRequest,
    ) {
        let Some(window) = self
            .windows
            .iter_mut()
            .find(|window| window.shell.alive() && window.draws(surface.wl_surface()))
        else {
            return;
        };
        if !window.mapped {
            match request {
                WindowStateRequest::Maximize => window.initial_maximized = true,
                WindowStateRequest::Unmaximize => window.initial_maximized = false,
                WindowStateRequest::Fullscreen => window.initial_fullscreen = true,
                WindowStateRequest::Unfullscreen => window.initial_fullscreen = false,
                WindowStateRequest::Minimize => {}
            }
            return;
        }
        let id = window.id;
        let Some(requester) = surface.wl_surface().client().map(|client| client.id()) else {
            return;
        };
        self.record_window_state_request_for(requester, id, request);
    }

    /// Records a window state request charged to `requester`; later requests on the same window and
    /// axis coalesce by replacing earlier ones here and in the generation's queue.
    pub(super) fn record_window_state_request_for(
        &mut self,
        requester: ClientId,
        window: u64,
        request: WindowStateRequest,
    ) {
        info!(
            event = "window_state_requested",
            window,
            request = ?request
        );
        let arriving = PendingWindowStateRequest {
            requester,
            window,
            request,
        };
        self.pending_window_state_requests
            .retain(|pending| !arriving.supersedes(pending));
        self.pending_window_state_requests.push(arriving);
    }

    /// Adopts an xdg or X11 window (mapped only after first committed buffer; focus is deferred to
    /// the generation). Unsized windows receive no compositor size until the client answers
    /// (`client_size` for X11, first commit for xdg).
    pub(super) fn adopt_window(
        &mut self,
        shell: WindowShell,
        rectangle: Rect,
        application: Option<String>,
        origin: WindowOrigin,
        client_size: ClientSize,
    ) -> u64 {
        let WindowOrigin {
            application_instance,
            launch_context,
            arrival,
            desktop_initiated,
        } = origin;
        if !client_size.awaited {
            shell.declare_geometry(rectangle);
        }
        let requester = self.shell_client(&shell);
        let client_connection = requester
            .clone()
            .map_or(0, |client| self.connection_identity(client));
        let id = self.next_window_id;
        self.next_window_id = self.next_window_id.saturating_add(1);
        self.windows.push(WindowRecord {
            tracks_sensitive_input: false,
            drawn_size: None,
            origin_parent: None,
            parent_is_foreign: false,
            id,
            shell,
            rectangle,
            anchor: WindowAnchor::default(),
            mapped: false,
            initial_maximized: false,
            initial_fullscreen: false,
            application,
            application_instance,
            launch_context,
            client_connection,
            arrival,
            client_size: client_size.asked,
            awaiting_client_size: client_size.awaited,
            presentation: WindowPresentation::default(),
            letterbox: Id::new(),
            awaiting_placement: false,
        });
        if let Some(origin) =
            application_instance.and_then(|instance| self.window_launch_origins.remove(&instance))
        {
            self.accept_window_handoff(&origin, id, true);
        }
        self.pending_client_events.push_from(
            requester,
            DesktopEvent::WindowArrived {
                window: id,
                desktop_initiated,
            },
        );
        self.windows_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        self.redraw_requested.everything();
        id
    }

    /// Returns the client connection charged for a window's requests (`None` if not yet known); X11
    /// windows are adopted before surface association and share their X server's Wayland
    /// connection.
    fn shell_client(&self, shell: &WindowShell) -> Option<ClientId> {
        match shell {
            WindowShell::Xdg(toplevel) => toplevel.wl_surface().client().map(|client| client.id()),
            WindowShell::X11(surface) => surface
                .xwm_id()
                .and_then(|xwm| self.xwayland_client(xwm))
                .or_else(|| {
                    surface
                        .wl_surface()
                        .and_then(|surface| surface.client().map(|client| client.id()))
                }),
        }
    }

    pub(super) fn window_client(&self, window: u64) -> Option<ClientId> {
        let record = self.windows.iter().find(|record| record.id == window)?;
        self.shell_client(&record.shell)
    }

    /// Marks a window mapped once it both knows its surface and holds a buffer, returning
    /// `Some(id)` on the transition. Because X11 Wayland commits and X11 window associations arrive
    /// in arbitrary order, both paths must call this.
    pub(super) fn note_window_content(&mut self, surface: &WlSurface) -> Option<u64> {
        let has_content = surface_has_content(surface);
        if !has_content {
            return None;
        }
        let index = self
            .windows
            .iter()
            .position(|window| window.draws(surface))?;
        let parent = self.control_origin_parent(&self.windows[index]);
        let window = &mut self.windows[index];
        if surface_mapping_change(window.mapped, has_content) != Some(SurfaceMappingChange::Mapped)
        {
            return None;
        }
        if window.origin_parent.is_none() {
            window.origin_parent = Some(parent);
        }
        window.mapped = true;
        // Shown once the desktop has placed it, which the request this
        // mapping makes owed is what does; a desktop that has failed is not
        // going to.
        window.awaiting_placement = self.desktop_error.is_none();
        let id = window.id;
        // Records an unsized client's first-commit size and updates `window.rectangle` around its
        // midpoint immediately so hit-testing, chrome, and placement anchors don't use an invented
        // placeholder size.
        if window.awaiting_client_size {
            if let Some(size) = shown_window(surface).size {
                let asked = WindowSize {
                    width: size.w,
                    height: size.h,
                };
                window.client_size = Some(asked);
                window.awaiting_client_size = false;
                // Outset by the desktop's frame/title-bar strip so chrome stands outside the
                // client's requested size, matching generation placement.
                let framed = window.presentation.frame.outset(Rect {
                    x: window.rectangle.x,
                    y: window.rectangle.y,
                    width: asked.width,
                    height: asked.height,
                });
                window.rectangle = Rect {
                    x: window.rectangle.x + (window.rectangle.width - framed.width) / 2,
                    y: window.rectangle.y + (window.rectangle.height - framed.height) / 2,
                    width: framed.width,
                    height: framed.height,
                };
            }
        }
        // A window held for its placement is recorded when it is released.
        if !window.awaiting_placement {
            window.record_shown();
        }
        // Replay once, maximize before fullscreen so leaving the screen can
        // restore the client's requested maximization. Clearing before dispatch
        // prevents later buffers, reloads or an ordinary remap replaying it.
        let initial_maximized = std::mem::take(&mut window.initial_maximized);
        let initial_fullscreen = std::mem::take(&mut window.initial_fullscreen);
        let application_id = window.application.clone();
        let xwm = window.shell.xwm_id();
        let launch_pid = match xwm {
            Some(xwm) => self.xwayland_launch_pid(xwm),
            None => self.launch_pid_of_client(surface),
        };
        if let (Some(application_id), Some(launch_pid)) = (application_id, launch_pid) {
            self.note_launch_drawn(&application_id, launch_pid);
        }
        if let Some(requester) = surface.client().map(|client| client.id()) {
            if initial_maximized {
                self.record_window_state_request_for(
                    requester.clone(),
                    id,
                    WindowStateRequest::Maximize,
                );
            }
            if initial_fullscreen {
                self.record_window_state_request_for(requester, id, WindowStateRequest::Fullscreen);
            }
        }
        // Flag `windows_changed` immediately on first content because this buffer's frame is
        // composed at the end of the current dispatch; deferring would render the window bare
        // without chrome until an unrelated event.
        self.windows_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        self.maybe_begin_toplevel_drag_for_window(id);
        Some(id)
    }

    /// Clears `mapped` when an xdg toplevel unmaps via a null-buffer commit (keeping its role
    /// alive), preventing stale chrome/pointer routing and satisfying the `xdg-toplevel-drag`
    /// detach requirement.
    fn note_xdg_window_unmap(&mut self, surface: &WlSurface) -> Option<u64> {
        let has_content = surface_has_content(surface);
        if has_content {
            return None;
        }
        let window = self
            .windows
            .iter_mut()
            .find(|window| matches!(&window.shell, WindowShell::Xdg(_)) && window.draws(surface))?;
        if surface_mapping_change(window.mapped, has_content)
            != Some(SurfaceMappingChange::Unmapped)
        {
            // The initial bufferless commit obtains an xdg configure. It is
            // not an unmap and must not detach a toplevel attached before its
            // first mapping, which is the usual tear-off workflow.
            return None;
        }
        window.mapped = false;
        let id = window.id;
        let shell = window.shell.clone();
        let application = window.application.clone();
        if self
            .pending_move_request
            .is_some_and(|request| request.window == id)
        {
            self.pending_move_request = None;
        }
        self.detach_toplevel_drags_for_shell(&shell);
        self.unmapped_parent_surface(surface);
        self.windows_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        info!(
            event = "application_unmapped",
            application_id = application.as_deref().unwrap_or("unmanaged"),
            window = id,
            role_alive = true
        );
        Some(id)
    }

    /// The launch a surface's own client belongs to, when that client is the
    /// launched program itself rather than something the broker started for
    /// it.
    fn launch_pid_of_client(&self, surface: &WlSurface) -> Option<u32> {
        let client = self.display_handle.get_client(surface.id()).ok()?;
        let state = client.get_data::<ClientState>()?;
        state
            .application
            .as_ref()
            .map(|identity| identity.launch_pid)
    }

    /// Removes a window and reassigns focus; intentionally a no-op for unadopted shells (e.g., X11
    /// override-redirect menus or windows destroyed before mapping).
    pub(super) fn forget_window(&mut self, shell: &WindowShell) {
        let previous_focus = self.focused_window;
        let Some(position) = self
            .windows
            .iter()
            .position(|window| window.shell.same_window(shell))
        else {
            return;
        };
        if let Some(surface) = self.windows[position].surface() {
            self.unmapped_parent_surface(&surface);
        }
        let removed = remove_canonical_window(
            &mut self.windows,
            &mut self.windows_changed,
            &mut self.state_revision,
            position,
        );
        if let Some(surface) = removed.surface() {
            self.revoke_exported_parent_surface(&surface);
        }
        let application = removed.application;
        self.detach_toplevel_drags_for_shell(shell);
        let next_focus = match previous_focus {
            Some(focused_window)
                if self
                    .windows
                    .iter()
                    .any(|window| window.id == focused_window && window.shell.alive()) =>
            {
                Some(focused_window)
            }
            // The topmost window the desktop is actually showing inherits the
            // focus; one the generation put away stays away.
            Some(_) => self
                .windows
                .iter()
                .rev()
                .find(|window| window.shell.alive() && window.presentation.shown)
                .map(|window| window.id),
            None => None,
        };
        self.synchronize_window_focus(next_focus);
        self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        self.redraw_requested.everything();
        info!(
            event = "application_unmapped",
            application_id = application.as_deref().unwrap_or("unmanaged"),
            window = removed.id,
            windows = self.windows.len()
        );
    }

    /// Registers a client's offered inlay surface and returns its generation ID; starts unplaced
    /// (`placement: None`) until the generation assigns coordinates, requiring a generation round
    /// trip.
    pub(super) fn adopt_inlay(
        &mut self,
        id: u64,
        resource: SeeddeskInlayV1,
        surface: WlSurface,
        role: String,
    ) {
        self.inlays.push(InlayRecord {
            id,
            resource: InlayResource::Offered(resource),
            layer: None,
            surface,
            role,
            mapped: false,
            placement: None,
            configured: None,
        });
        self.inlays_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        info!(event = "shell_inlay_offered", inlay = id);
    }

    pub(super) fn forget_inlay(&mut self, id: u64) {
        let Some(position) = self.inlays.iter().position(|inlay| inlay.id == id) else {
            return;
        };
        let inlay = self.inlays.remove(position);
        self.inlays_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        // Only a placed inlay was on a screen, and only its own box has to be
        // repainted to take it off one.
        if let Some(placement) = inlay.placement {
            self.redraw_requested.region(placement);
        }
        info!(event = "shell_inlay_withdrawn", inlay = inlay.id);
    }

    fn note_inlay_content(&mut self, surface: &WlSurface) -> Option<u64> {
        if !surface_has_content(surface) {
            return None;
        }
        let inlay = self
            .inlays
            .iter_mut()
            .find(|inlay| &inlay.surface == surface)?;
        if inlay.mapped {
            return None;
        }
        inlay.mapped = true;
        self.inlays_changed = true;
        self.state_revision = self.state_revision.saturating_add(1);
        Some(inlay.id)
    }

    pub(super) fn inlay_of(&self, surface: &WlSurface) -> Option<&InlayRecord> {
        self.inlays.iter().find(|inlay| &inlay.surface == surface)
    }

    /// Every inlay a frame draws, front to back: the newest offer stands
    /// above an older one wherever a shell placed two of them over each other.
    pub(super) fn inlay_snapshots(&self) -> Vec<InlaySnapshot> {
        self.local_input_popup()
            .into_iter()
            .chain(self.inlays.iter().rev().filter_map(|inlay| {
                let rectangle = inlay.presented()?;
                Some(InlaySnapshot {
                    surface: inlay.surface.clone(),
                    rectangle,
                    callback_output: callback_output_index(rectangle, &self.desktop_outputs)
                        .and_then(|index| self.desktop_output_globals.get(index).cloned()),
                    level: inlay.level(),
                })
            }))
            .collect()
    }

    pub(super) fn inlay_render_signature(&self) -> Vec<(u64, Rect)> {
        self.inlays
            .iter()
            .filter_map(|inlay| Some((inlay.id, inlay.presented()?)))
            .collect()
    }

    /// Returns client-positioned overlays (xdg popups and X11 override-redirect windows) as offsets
    /// from the window's origin; drawn and hit-tested above the window outside its generation
    /// rectangle.
    fn window_overlays(
        &self,
        window: &WindowRecord,
    ) -> Vec<(WlSurface, SmithayPoint<i32, Logical>)> {
        let Some(surface) = window.surface() else {
            return Vec::new();
        };
        let mut overlays = window_popup_offsets(&surface);
        // An X11 window being typed into shows the engine's candidate list,
        // which its server's bridge holds.
        overlays.extend(self.x_input_method_popups(&surface, window.surface_origin()));
        if self.topmost_x11_window(window.shell.xwm_id()) != Some(window.id) {
            return overlays;
        }
        let window_origin = window.surface_origin();
        // An Xwayland surface carries the X window's own content and nothing
        // else, so where the X server put that window is where the surface
        // goes.
        overlays.extend(
            self.override_redirect_surfaces(window.shell.xwm_id())
                .map(|(surface, origin)| (surface, origin - window_origin)),
        );
        overlays
    }

    /// Returns the frontmost presented window of `xwm`; X11 override-redirect menus belong to the X
    /// server rather than a specific window, so they are stacked above its topmost presented
    /// window.
    fn topmost_x11_window(&self, xwm: Option<XwmId>) -> Option<u64> {
        let xwm = xwm?;
        self.windows
            .iter()
            .rev()
            .find(|window| window.presented() && window.shell.xwm_id() == Some(xwm))
            .map(|window| window.id)
    }

    /// Returns the topmost mapped window of `xwm` regardless of presentation visibility, so
    /// approved individual-window captures keep tracking X11 overlays while hidden on another
    /// virtual desktop.
    fn topmost_mapped_x11_window(&self, xwm: Option<XwmId>) -> Option<u64> {
        let xwm = xwm?;
        self.windows
            .iter()
            .rev()
            .find(|window| {
                window.shell.alive() && window.mapped && window.shell.xwm_id() == Some(xwm)
            })
            .map(|window| window.id)
    }

    /// One X server's mapped override-redirect surfaces, newest first, which
    /// is front to back: a submenu is opened after the menu it comes out of
    /// and stands in front of it.
    fn override_redirect_surfaces(
        &self,
        xwm: Option<XwmId>,
    ) -> impl Iterator<Item = (WlSurface, SmithayPoint<i32, Logical>)> + '_ {
        self.xwayland
            .iter()
            .filter(move |instance| instance.xwm.as_ref().map(X11Wm::id) == xwm)
            .flat_map(|instance| instance.override_redirect.iter().rev())
            .filter(|surface| surface.alive() && surface.is_mapped())
            .filter_map(|surface| Some((surface.wl_surface()?, surface.geometry().loc)))
    }

    /// Records `root`'s new drawn size and notifies the generation only for independently
    /// transformed windows so transitions waiting on a resize can advance; stationary windows stay
    /// silent.
    fn note_window_redrawn(&mut self, root: &WlSurface) {
        let Some(window) = self.windows.iter_mut().find(|window| window.draws(root)) else {
            return;
        };
        let size = shown_window(root).size;
        let before = std::mem::replace(&mut window.drawn_size, size);
        let Some(size) = size.filter(|size| before != Some(*size)) else {
            return;
        };
        let id = window.id;
        let moving = self
            .desktop_appearance
            .gpu_scene
            .windows
            .iter()
            .any(|visual| visual.window == id && !visual.is_identity());
        if moving {
            let requester = root.client().map(|client| client.id());
            self.pending_client_events.push_from(
                requester,
                DesktopEvent::WindowRedrawn {
                    window: id,
                    width: size.w,
                    height: size.h,
                },
            );
        }
    }

    /// Snapshots all presented windows, marking protected windows and their popups private and
    /// withholding bending/shaders on all other windows whenever a protected window is shown.
    pub(super) fn window_snapshots(&self) -> Vec<WindowSnapshot> {
        self.window_snapshots_on(None)
    }

    /// Per-display variant of `window_snapshots` (`None` = all displays): bending and shaders on
    /// other windows are only withheld when a protected window reaches `display`.
    pub(super) fn window_snapshots_on(&self, display: Option<Rect>) -> Vec<WindowSnapshot> {
        let mut windows: Vec<_> = self
            .windows
            .iter()
            .filter(|window| window.presented())
            .filter_map(|window| self.window_snapshot(window, self.window_overlays(window)))
            .collect();
        self.protect_private_windows(&mut windows, display);
        windows
    }

    /// Snapshots a single mapped window for an approved window capture, deliberately ignoring
    /// `presentation.shown` (virtual-desktop hiding) and emitting no frame callbacks.
    pub(super) fn capture_window_snapshot(&self, id: u64) -> Option<WindowSnapshot> {
        let window = self
            .windows
            .iter()
            .find(|window| window.id == id && window.shell.alive() && window.mapped)?;
        let surface = window.surface()?;
        let mut overlays = window_popup_offsets(&surface);
        if self.topmost_mapped_x11_window(window.shell.xwm_id()) == Some(window.id) {
            let window_origin = window.surface_origin();
            overlays.extend(
                self.override_redirect_surfaces(window.shell.xwm_id())
                    .map(|(surface, origin)| (surface, origin - window_origin)),
            );
        }
        let mut snapshot = self.window_snapshot(window, overlays)?;
        // An explicit window source is its fixed client canvas, independently
        // of the presentation animation in the desktop composition.
        snapshot.visual = None;
        Some(snapshot)
    }

    pub(super) fn window_snapshot(
        &self,
        window: &WindowRecord,
        overlays: Vec<(WlSurface, SmithayPoint<i32, Logical>)>,
    ) -> Option<WindowSnapshot> {
        let window_origin = window.surface_origin();
        let placement = window.placement();
        Some(WindowSnapshot {
            id: window.id,
            private_input: window.shows_sensitive_input(),
            visual: self
                .desktop_appearance
                .gpu_scene
                .windows
                .iter()
                .find(|value| value.window == window.id)
                .cloned(),
            surface: window.surface()?,
            origin: window_origin,
            outer_rectangle: window.rectangle,
            rectangle: window.client_rectangle(),
            callback_output: callback_output_index(window.rectangle, &self.desktop_outputs)
                .and_then(|index| self.desktop_output_globals.get(index).cloned()),
            // A popup's origin stays in the window's own surface space, from
            // the anchor the client was told it stands at; the rectangle is
            // where it is actually shown.
            popups: overlays
                .into_iter()
                .map(|(surface, offset)| PopupSnapshot {
                    rectangle: placement
                        .covering_rectangle(bbox_from_surface_tree(&surface, offset)),
                    surface,
                    origin: window_origin + offset,
                })
                .collect(),
            placement,
            fitted: window
                .presentation
                .content_fit
                .zip(window.content_picture())
                .map(|(fit, picture)| FittedPicture {
                    picture,
                    scaling: fit.scaling,
                    letterbox: window.letterbox.clone(),
                }),
        })
    }

    /// Minimal render signature (id, rect, fit) in `window_snapshots` stacking order; compared
    /// across state transitions to detect layout/geometry changes (content updates request redraws
    /// independently).
    pub(super) fn window_render_signature(&self) -> Vec<(u64, Rect, Option<WindowContentFit>)> {
        self.windows
            .iter()
            .filter(|window| window.presented())
            .map(|window| (window.id, window.rectangle, window.presentation.content_fit))
            .collect()
    }

    /// The render scale of the display at `index`, and 1.0 for a surface that
    /// is on no display at all — the one size a client is never magnified
    /// from.
    fn display_render_scale(&self, index: Option<usize>) -> f64 {
        index
            .and_then(|index| self.desktop_displays.get(index))
            .map_or(1.0, |display| f64::from(display.scale_percent) / 100.0)
    }

    fn window_render_scale(&self, rectangle: Rect) -> f64 {
        self.display_render_scale(output_for_window_index(rectangle, &self.desktop_outputs))
    }

    /// Redirects Wayland DnD offers over X11 surfaces to that server's `XDragBridge` surface at
    /// desktop origin (so delivered coordinates are desktop-relative); returns `None` if no bridge
    /// is ready rather than letting Xwayland silently drop or fake-accept the drag.
    fn drag_focus(
        &self,
        focus: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        if self.active_drag.is_none() {
            return focus;
        }
        let (surface, origin) = focus?;
        let Ok(client) = self.display_handle.get_client(surface.id()) else {
            return Some((surface, origin));
        };
        let Some(instance) = self
            .xwayland
            .iter()
            .find(|instance| instance.client.id() == client.id())
        else {
            return Some((surface, origin));
        };
        let bridge = instance
            .drag_bridge
            .as_ref()
            .and_then(|bridge| bridge.surface.clone())
            .filter(WlSurface::is_alive)?;
        Some((bridge, SmithayPoint::from((0.0, 0.0))))
    }

    /// Registers the surface created by a broker-spawned `XDragBridge` child as its X server's DnD
    /// proxy once the child finishes creating its two drag objects.
    fn note_drag_bridge_surface(&mut self, surface: &WlSurface) {
        let Some(client) = surface.client() else {
            return;
        };
        let client = client.id();
        for instance in &mut self.xwayland {
            let Some(bridge) = instance.drag_bridge.as_mut() else {
                continue;
            };
            if bridge.client == client && bridge.surface.is_none() {
                bridge.surface = Some(surface.clone());
                info!(
                    event = "x_drag_bridge_attached",
                    display_number = instance.display_number
                );
                // The bridge is also its server's input method, and the
                // keyboard may already be on one of that server's windows.
                let focus = self
                    .keyboard
                    .current_focus()
                    .map(|target| target.surface().clone());
                self.follow_keyboard_with_text_input(focus.as_ref());
                return;
            }
        }
    }

    pub(super) fn client_dnd_icon_snapshot_at(
        &self,
        pointer: crate::model::Point,
    ) -> Option<ClientDndIconSnapshot> {
        let icon = self
            .client_dnd_icon
            .as_ref()
            .filter(|icon| icon.surface.is_alive())?;
        let origin = dnd_icon_origin(pointer);
        Some(ClientDndIconSnapshot {
            rectangle: logical_rect(bbox_from_surface_tree(&icon.surface, origin)),
            surface: icon.surface.clone(),
            origin,
            callback_output: icon.output.clone(),
        })
    }

    pub(super) fn client_dnd_icon_snapshot(&self) -> Option<ClientDndIconSnapshot> {
        self.client_dnd_icon_snapshot_at(self.pointer_positions.input)
    }

    /// Starts showing the optional surface Smithay accepted for a core DnD
    /// grab. A source-less, same-client drag is still allowed an icon, so this
    /// is independent of whether the grab carries a `wl_data_source`.
    pub(super) fn start_client_dnd_icon(&mut self, surface: Option<WlSurface>) {
        self.stop_client_dnd_icon();
        let Some(surface) = surface else {
            return;
        };
        self.client_dnd_icon = Some(ClientDndIcon {
            surface,
            output: None,
        });
        self.synchronize_client_dnd_icon_output(true);
        self.redraw_requested.everything();
    }

    /// Removes the icon and the output relationship it was given. The old
    /// pixels have to be repainted even when the client destroyed its surface
    /// before the grab itself ended.
    pub(super) fn stop_client_dnd_icon(&mut self) {
        let Some(icon) = self.client_dnd_icon.take() else {
            return;
        };
        if let Some(output) = icon.output {
            output.leave(&icon.surface);
        }
        self.redraw_requested.everything();
    }

    /// Updates the DnD icon's `wl_output` and preferred fractional scale; `restate_scale = false`
    /// suppresses duplicate events on pointer motion, while `true` forces updates on display
    /// reconfiguration when scale changes without changing the output.
    fn synchronize_client_dnd_icon_output(&mut self, restate_scale: bool) {
        let index = output_for_point_index(self.pointer_positions.input, &self.desktop_outputs);
        let output = index.and_then(|index| self.desktop_output_globals.get(index).cloned());
        let scale = self.display_render_scale(index);
        let Some(icon) = self.client_dnd_icon.as_ref() else {
            return;
        };
        let surface = icon.surface.clone();
        let previous = icon.output.clone();
        if previous == output && !restate_scale {
            return;
        }
        if previous != output {
            if let Some(previous) = previous {
                previous.leave(&surface);
            }
            if let Some(output) = output.as_ref() {
                output.enter(&surface);
            }
            if let Some(icon) = self.client_dnd_icon.as_mut() {
                icon.output.clone_from(&output);
            }
        }
        compositor::with_states(&surface, |states| {
            fractional_scale::with_fractional_scale(states, |fractional| {
                fractional.set_preferred_scale(scale);
            });
        });
    }

    /// Resolves the client cursor surface at `pointer`; returns `None` while the tree is
    /// uncommitted or bufferless so the generation's cursor spans remain the fallback.
    fn client_cursor_surface_snapshot_at(
        &self,
        pointer: crate::model::Point,
    ) -> Option<ClientCursorSurfaceSnapshot> {
        let cursor = self
            .client_cursor_surface
            .as_ref()
            .filter(|cursor| cursor.surface.is_alive())?;
        let origin = cursor_surface_origin(pointer, cursor.hotspot);
        let rectangle = logical_rect(bbox_from_surface_tree(&cursor.surface, origin));
        (rectangle.width > 0 && rectangle.height > 0).then(|| ClientCursorSurfaceSnapshot {
            surface: cursor.surface.clone(),
            origin,
            rectangle,
            callback_output: cursor.output.clone(),
            withheld: false,
        })
    }

    /// Returns the client cursor snapshot only when the generation selects the generic
    /// client-cursor source, letting shell resize/inspection cursors override it.
    pub(super) fn visible_client_cursor_surface_snapshot_at(
        &self,
        pointer: crate::model::Point,
    ) -> Option<ClientCursorSurfaceSnapshot> {
        (self.desktop_appearance.cursor_presentation == CursorPresentation::ClientSurface)
            .then(|| self.client_cursor_surface_snapshot_at(pointer))?
    }

    /// Like [`Self::visible_client_cursor_surface_snapshot_at`], marking the
    /// picture withheld whenever its whole surface-tree box intersects
    /// SeedDesk's foreground or, on a plane standing above programs, any
    /// pointer-opaque shell element.
    pub(super) fn client_cursor_surface_to_draw_at(
        &self,
        pointer: crate::model::Point,
    ) -> Option<ClientCursorSurfaceSnapshot> {
        let mut snapshot = self.visible_client_cursor_surface_snapshot_at(pointer)?;
        snapshot.withheld = self.client_cursor_touches_protected_art(snapshot.rectangle);
        Some(snapshot)
    }

    fn client_cursor_touches_protected_art(&self, rectangle: Rect) -> bool {
        let cursor = crate::desktop_protocol::SceneRect::from_logical(rectangle);
        if self
            .desktop_appearance
            .foreground
            .iter()
            .any(|element| element.rectangle.intersection(cursor).is_some())
        {
            return true;
        }
        self.desktop_appearance.scene_plane.above_clients()
            && (self.desktop_scene.iter().any(|element| {
                element.pointer_opaque && element.rectangle.intersection(cursor).is_some()
            }) || self.desktop_scene_rasters.iter().any(|element| {
                element.pointer_opaque && element.rectangle.intersection(cursor).is_some()
            }))
    }

    pub(super) fn visible_client_cursor_surface_snapshot(
        &self,
    ) -> Option<ClientCursorSurfaceSnapshot> {
        self.visible_client_cursor_surface_snapshot_at(self.pointer_positions.input)
    }

    /// Damages both old and new cursor placements; caller must snapshot `before` prior to focus
    /// routing because leaving a client resets its cursor and would otherwise drop the old damage
    /// rect.
    pub(super) fn damage_client_cursor_transition_from(
        &mut self,
        before: Option<ClientCursorSurfaceSnapshot>,
    ) {
        let after = self.visible_client_cursor_surface_snapshot();
        for rectangle in before
            .into_iter()
            .chain(after)
            .map(|snapshot| snapshot.rectangle)
        {
            self.redraw_requested.region(rectangle);
        }
    }

    /// Updates the retained Wayland cursor surface, copying the hotspot each `set_cursor` call
    /// because Smithay overwrites it on the surface before invoking the handler and the prior
    /// placement is needed for damage.
    pub(super) fn apply_client_cursor(&mut self, image: CursorImageStatus) {
        let requested = match image {
            CursorImageStatus::Hidden => {
                self.set_client_cursor_surface(None);
                PointerCursor::Hidden
            }
            CursorImageStatus::Surface(surface) => {
                self.set_client_cursor_surface(Some(surface));
                PointerCursor::ClientSurface
            }
            CursorImageStatus::Named(icon) => {
                self.set_client_cursor_surface(None);
                pointer_cursor_for(icon)
            }
        };
        if self.pointer_cursor != requested {
            self.pointer_cursor = requested;
            self.pointer_cursor_changed = true;
        }
    }

    fn set_client_cursor_surface(&mut self, surface: Option<WlSurface>) {
        let before = self.visible_client_cursor_surface_snapshot();
        let replacement = surface.map(|surface| {
            let hotspot = compositor::with_states(&surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .expect("Smithay records cursor-surface attributes before the seat callback")
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .hotspot
            });
            let output = self
                .client_cursor_surface
                .as_ref()
                .filter(|current| current.surface == surface)
                .and_then(|current| current.output.clone());
            ClientCursorSurface {
                surface,
                hotspot,
                output,
            }
        });
        if let Some(previous) = self.client_cursor_surface.take() {
            let reused = replacement
                .as_ref()
                .is_some_and(|replacement| replacement.surface == previous.surface);
            if !reused {
                self.synchronize_surface_tree_scale(&previous.surface, None);
            }
        }
        self.client_cursor_surface = replacement;
        self.synchronize_client_cursor_surface_output(false);
        self.damage_client_cursor_transition_from(before);
    }

    /// Cleans up a destroyed cursor root and forces a full redraw on child destruction; Smithay
    /// runs destroy hooks after releasing the buffer, so the old rect cannot be recovered from
    /// surface state.
    fn client_cursor_surface_destroyed(&mut self, surface: &WlSurface) {
        let Some(cursor) = self.client_cursor_surface.as_ref() else {
            return;
        };
        if cursor.surface == *surface {
            self.client_cursor_surface = None;
            if self.pointer_cursor == PointerCursor::ClientSurface {
                self.pointer_cursor = PointerCursor::Default;
                self.pointer_cursor_changed = true;
            }
        }
        self.redraw_requested.everything();
    }

    /// Follows the pointer's display with a client cursor surface's output and
    /// preferred fractional scale. The cursor is drawn only on the output
    /// carrying its hotspot, matching the generation-drawn cursor.
    fn synchronize_client_cursor_surface_output(&mut self, restate_scale: bool) {
        let index = output_for_point_index(self.pointer_positions.input, &self.desktop_outputs);
        let output = index.and_then(|index| self.desktop_output_globals.get(index).cloned());
        let Some(cursor) = self.client_cursor_surface.as_ref() else {
            return;
        };
        let surface = cursor.surface.clone();
        let previous = cursor.output.clone();
        if previous == output && !restate_scale {
            return;
        }
        if let Some(cursor) = self.client_cursor_surface.as_mut() {
            cursor.output.clone_from(&output);
        }
        self.synchronize_surface_tree_scale(&surface, index);
    }

    /// Tracks explicit vs implicit DMA-BUF commits per managed X server (content-free). Unlike
    /// arbitrary Wayland clients, SeedDesk builds Xwayland with `linux-drm-syncobj-v1`, so implicit
    /// commits while explicit sync is offered signal a regression causing missing-fence flicker.
    fn record_x_server_dmabuf_commit(&mut self, client: &Client, explicit: bool) {
        let offered = self.explicit_sync.is_some();
        let client_id = client.id();
        let Some(instance) = self
            .xwayland
            .iter_mut()
            .find(|instance| instance.client.id() == client_id)
        else {
            return;
        };
        if explicit {
            performance::recorder().increment(Counter::XwaylandDmabufCommitsExplicit);
            if !instance.explicit_sync_seen {
                instance.explicit_sync_seen = true;
                info!(
                    event = "xwayland_explicit_sync_active",
                    display_number = instance.display_number,
                    "this application's X server states the moment its drawing finished"
                );
            }
            return;
        }
        performance::recorder().increment(Counter::XwaylandDmabufCommitsImplicit);
        if !offered || instance.implicit_sync_reported {
            return;
        }
        instance.implicit_sync_reported = true;
        warn!(
            event = "xwayland_explicit_sync_absent",
            display_number = instance.display_number,
            "the broker offers linux-drm-syncobj-v1 and this application's X server committed a buffer without an acquire point; on a device that attaches no implicit fence, its windows can show a previous repaint"
        );
    }

    /// Returns a privacy-safe output key for callback timing (cursor -> hotspot, subsurface ->
    /// root, popup -> window, X11 OR -> owner window); unassociated surfaces stay `None` (aggregate
    /// only).
    fn performance_output_key_for_surface(&self, surface: &WlSurface) -> Option<String> {
        let root = root_surface(surface);
        if let Some(cursor) = self
            .client_cursor_surface
            .as_ref()
            .filter(|cursor| cursor.surface == root)
        {
            return cursor
                .output
                .as_ref()
                .map(|output| performance::normalized_key(&output.name()));
        }
        if let Some(icon) = self
            .client_dnd_icon
            .as_ref()
            .filter(|icon| icon.surface == root)
        {
            return icon
                .output
                .as_ref()
                .map(|output| performance::normalized_key(&output.name()));
        }
        let rectangle = if let Some(inlay) = self.inlays.iter().find(|inlay| inlay.surface == root)
        {
            inlay.presented()?
        } else {
            let window_root = self
                .popups
                .find_popup(&root)
                .and_then(|popup| find_popup_root_surface(&popup).ok())
                .unwrap_or_else(|| root.clone());
            if let Some(window) = self
                .windows
                .iter()
                .find(|window| window.shell.alive() && window.draws(&window_root))
            {
                window.rectangle
            } else {
                let owner = self.override_redirect_owner(&root)?;
                self.windows
                    .iter()
                    .find(|window| window.id == owner && window.shell.alive())?
                    .rectangle
            }
        };
        let index = callback_output_index(rectangle, &self.desktop_outputs)?;
        let output = self.desktop_output_globals.get(index)?;
        Some(performance::normalized_key(&output.name()))
    }

    /// Assigns each mapped window (and its subsurfaces/popups) to a single `wl_output` via
    /// `output_for_window_index` and pushes both integer `wl_output` enter/leave and fractional
    /// scale.
    pub(super) fn synchronize_surface_scales(&mut self) {
        let outputs = self.desktop_outputs.clone();
        let assignments = self
            .windows
            .iter()
            .filter(|window| window.shell.alive())
            .map(|window| {
                let index = output_for_window_index(window.rectangle, &outputs);
                let mut roots = Vec::from_iter(window.surface());
                roots.extend(
                    self.window_overlays(window)
                        .into_iter()
                        .map(|(surface, _)| surface),
                );
                (index, roots)
            })
            .collect::<Vec<_>>();
        // An inlay is a client surface on exactly one display too, and one
        // that is never magnified: its whole point is a crisp icon, so it has
        // to hear the render scale of the display the shell put it on.
        let assignments = assignments
            .into_iter()
            .chain(self.inlays.iter().map(|inlay| {
                let index = inlay
                    .placement
                    .and_then(|placement| output_for_window_index(placement, &outputs));
                (index, vec![inlay.surface.clone()])
            }))
            .collect::<Vec<_>>();
        for (index, roots) in assignments {
            for root in roots {
                self.synchronize_surface_tree_scale(&root, index);
                self.synchronize_application_frame_output(&root);
            }
        }
        self.synchronize_client_dnd_icon_output(true);
        self.synchronize_client_cursor_surface_output(true);
    }

    /// Updates `wl_output` enter/leave and fractional scale for every surface in `root`'s tree;
    /// integer-scale clients read `wl_surface.enter` per surface, so notifying only `root` leaves
    /// child views/decorations stuck at scale 1.
    fn synchronize_surface_tree_scale(&self, root: &WlSurface, index: Option<usize>) {
        let scale = self.display_render_scale(index);
        with_surfaces_surface_tree(root, |surface, states| {
            for (candidate, output) in self.desktop_output_globals.iter().enumerate() {
                if Some(candidate) == index {
                    output.enter(surface);
                } else {
                    output.leave(surface);
                }
            }
            fractional_scale::with_fractional_scale(states, |fractional| {
                fractional.set_preferred_scale(scale);
            });
        });
    }

    /// Resolves a surface's output index through its root role (window, popup's parent window, X11
    /// OR's server window, or inlay) so late fractional-scale requests match
    /// `synchronize_surface_scales`.
    fn surface_output_index(&self, surface: &WlSurface) -> Option<usize> {
        let root = root_surface(surface);
        if self
            .client_cursor_surface
            .as_ref()
            .is_some_and(|cursor| cursor.surface == root)
        {
            return output_for_point_index(self.pointer_positions.input, &self.desktop_outputs);
        }
        if let Some(inlay) = self.inlays.iter().find(|inlay| inlay.surface == root) {
            return inlay
                .placement
                .and_then(|placement| output_for_window_index(placement, &self.desktop_outputs));
        }
        let window_root = self
            .popups
            .find_popup(&root)
            .and_then(|popup| find_popup_root_surface(&popup).ok())
            .unwrap_or_else(|| root.clone());
        let rectangle = self
            .windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&window_root))
            .map(|window| window.rectangle)
            .or_else(|| {
                let owner = self.override_redirect_owner(&root)?;
                self.windows
                    .iter()
                    .find(|window| window.id == owner && window.shell.alive())
                    .map(|window| window.rectangle)
            })?;
        output_for_window_index(rectangle, &self.desktop_outputs)
    }

    /// Hit-tests inlays newest-first by shell box then client input region (so empty pixels fall
    /// through); walks `self.inlays` directly to avoid cloning surface handles on every pointer
    /// motion.
    fn inlay_focus_at(
        &self,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        if let Some(popup) = self.local_input_popup_at(point) {
            return Some(popup);
        }
        self.inlay_records_focus_at(point, InlayRecord::above_shell)
    }

    pub(super) fn inlay_records_focus_at(
        &self,
        point: crate::model::Point,
        include: impl Fn(&InlayRecord) -> bool,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        self.inlays
            .iter()
            .rev()
            .filter(|inlay| include(inlay))
            .find_map(|inlay| {
                let placement = inlay.presented()?;
                if !placement.contains(point) {
                    return None;
                }
                let origin = SmithayPoint::<i32, Logical>::from((placement.x, placement.y));
                let point_in_inlay = SmithayPoint::<f64, Logical>::from((
                    point.x - f64::from(placement.x),
                    point.y - f64::from(placement.y),
                ));
                under_from_surface_tree(
                    &inlay.surface,
                    point_in_inlay,
                    (0, 0),
                    WindowSurfaceType::ALL,
                )
                .map(|(surface, surface_origin)| (surface, (origin + surface_origin).to_f64()))
            })
    }

    pub(super) fn window_pointer_owned_by_desktop(&self, window: &WindowRecord) -> bool {
        self.pointer_claims_answered()
            && window.presentation.pointer_input == WindowPointerInput::Desktop
    }

    fn window_id_pointer_owned_by_desktop(&self, id: u64) -> bool {
        self.pointer_claims_answered()
            && self.windows.iter().any(|window| {
                window.id == id
                    && window.presented()
                    && window.presentation.pointer_input == WindowPointerInput::Desktop
            })
    }

    /// Whether the desktop's active theme hint names an Asset Repository theme
    /// rather than Original or a built-in theme.
    pub(super) fn active_theme_is_repository(&self) -> bool {
        self.desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref()
            .is_some_and(crate::desktop_protocol::ActiveThemeHint::is_repository_theme)
    }

    /// Resolves the topmost pointer target at `point` in visual stacking order,
    /// distinguishing a client surface from a desktop-owned presented window
    /// (`WindowPointerInput::Desktop`) so that desktop-owned windows block
    /// delivery to themselves and lower clients without capturing points
    /// outside their presented geometry or above their stacking level.
    fn pointer_target_at(&self, point: crate::model::Point) -> PointerTarget {
        // Exclusive (lock screen) blocks all client surfaces everywhere—including unrendered
        // displays and inlays—to avoid leaking motion. Modal claims pointer-opaque shell spans;
        // Inspection keeps underlying hover active while `apply_input` intercepts buttons/axes.
        if self.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            return PointerTarget::None;
        }
        let claimed =
            point_claimed_by_shell(&self.desktop_scene, &self.desktop_scene_rasters, point);
        // For shell planes above clients claiming pointer focus, test opaque shell spans before
        // inlays/popups while preserving the local IME popup exemption.
        let plane = self.desktop_appearance.scene_plane;
        if claimed && plane.above_clients() && plane.claims_pointer_focus() {
            return self
                .local_input_popup_at(point)
                .map_or(PointerTarget::None, |(surface, origin)| {
                    PointerTarget::Client(surface, origin)
                });
        }
        // Hit-test inlays before shell art so tray icons sitting on a pointer-opaque bar receive
        // clicks inside their shell-assigned box.
        if let Some((surface, origin)) = self.inlay_focus_at(point) {
            return PointerTarget::Client(surface, origin);
        }
        // Hoist `toplevel_drag_excluded_window` outside the window loop; resolving the dragged
        // window walks extension objects and windows, which would make DnD hit-testing O(N^2) on
        // every motion event.
        let excluded_window = self.toplevel_drag_excluded_window();
        // Test the frontmost window's overlays before the shell scene, matching render order so
        // open menus cover and intercept clicks over the focus ring or bar.
        let top_id = self
            .windows
            .iter()
            .rev()
            .find(|window| {
                window.presented()
                    && self
                        .desktop_appearance
                        .gpu_scene
                        .accepts_window_input(window.id)
                    && Some(window.id) != excluded_window
            })
            .map(|window| window.id);
        if let Some(top_id) = top_id {
            if let Some(top) = self
                .windows
                .iter()
                .find(|window| window.id == top_id && window.presented())
            {
                if !self.window_pointer_owned_by_desktop(top) {
                    if let Some((surface, origin)) = self.overlay_focus_at(top, point) {
                        return PointerTarget::Client(surface, origin);
                    }
                }
            }
        }
        if claimed && self.desktop_appearance.scene_plane.claims_pointer_focus() {
            return PointerTarget::None;
        }
        // Top panels stand over the windows and under the shell's own art,
        // which was tested just above.
        if let Some((surface, origin)) = self.inlay_records_focus_at(point, |inlay| {
            inlay.level() == Some(crate::desktop_protocol::LayerLevel::Top)
        }) {
            return PointerTarget::Client(surface, origin);
        }
        let mut caught_at = None;
        for window in self
            .windows
            .iter()
            .rev()
            .filter(|window| window.presented())
            .filter(|window| Some(window.id) != excluded_window)
        {
            if !self
                .desktop_appearance
                .gpu_scene
                .accepts_window_input(window.id)
            {
                // A window flying on its own takes no input, and the desktop
                // takes the pointer where it is drawn now, so a press there
                // catches it rather than reaching what it flies over.
                let at = *caught_at.get_or_insert_with(crate::clock::behaviour);
                if self.window_catches_at(window.id, point, at) {
                    return PointerTarget::DesktopWindow(window.id);
                }
                continue;
            }
            if self.window_pointer_owned_by_desktop(window) {
                if window.rectangle.contains(point) {
                    return PointerTarget::DesktopWindow(window.id);
                }
                continue;
            }
            let overlays_already_tested = top_id == Some(window.id);
            if !overlays_already_tested {
                if let Some((surface, origin)) = self.overlay_focus_at(window, point) {
                    return PointerTarget::Client(surface, origin);
                }
            }
            if let Some((surface, origin)) = self.window_content_focus_at(window, point) {
                return PointerTarget::Client(surface, origin);
            }
            // The bars are drawn opaque over everything behind them, so a
            // press there must not reach a window nobody can see.
            if Self::window_bars_at(window, point) {
                return PointerTarget::None;
            }
        }
        // Bottom and background panels stand under every window.
        if let Some((surface, origin)) = self.inlay_records_focus_at(point, |inlay| {
            matches!(
                inlay.level(),
                Some(
                    crate::desktop_protocol::LayerLevel::Bottom
                        | crate::desktop_protocol::LayerLevel::Background
                )
            )
        }) {
            return PointerTarget::Client(surface, origin);
        }
        PointerTarget::None
    }

    fn window_catches_at(&self, id: u64, point: crate::model::Point, at: Instant) -> bool {
        let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
        self.desktop_appearance
            .gpu_scene
            .windows
            .iter()
            .find(|transform| transform.window == id && transform.catch.is_some())
            .is_some_and(|transform| {
                self.presentation_tracks
                    .window_at(transform, at)
                    .catches([point.x * unit, point.y * unit])
            })
    }

    pub(super) fn desktop_owned_window_at(&self, point: crate::model::Point) -> Option<u64> {
        match self.pointer_target_at(point) {
            PointerTarget::DesktopWindow(window) => Some(window),
            PointerTarget::Client(..) | PointerTarget::None => None,
        }
    }

    pub(super) fn pointer_focus_at(
        &self,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        match self.pointer_target_at(point) {
            PointerTarget::Client(surface, origin) => Some((surface, origin)),
            PointerTarget::DesktopWindow(_) | PointerTarget::None => None,
        }
    }

    /// Resolves a touch target; unlike pointer motion (which keeps hover active under Inspection
    /// scenes), touch has button-like activation semantics and is blocked by Modal and Inspection
    /// scenes.
    pub(super) fn touch_focus_at(
        &self,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        if modal_pointer_claim_at(
            self.desktop_appearance.scene_plane,
            &self.desktop_scene,
            &self.desktop_scene_rasters,
            point,
        ) {
            None
        } else {
            self.pointer_focus_at(point)
        }
    }

    pub(super) fn overlay_focus_at(
        &self,
        window: &WindowRecord,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        let placement = window.placement();
        let point_in_window = placement.to_surface(point);
        self.window_overlays(window)
            .into_iter()
            .find_map(|(surface, offset)| {
                under_from_surface_tree(&surface, point_in_window, offset, WindowSurfaceType::ALL)
            })
            .map(|(surface, surface_origin)| {
                (
                    surface,
                    SurfacePlacement::delivery_origin(
                        point,
                        point_in_window - surface_origin.to_f64(),
                    ),
                )
            })
    }

    /// Hit-tests a window's own content (excluding overlays, title-bar strip, and shadows outside
    /// window bounds); fitted windows test only their picture viewport and return scaled
    /// coordinates.
    pub(super) fn window_content_focus_at(
        &self,
        window: &WindowRecord,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        if !window.client_reaches(point) {
            return None;
        }
        let point_in_window = window.placement().to_surface(point);
        under_from_surface_tree(
            &window.surface()?,
            point_in_window,
            (0, 0),
            WindowSurfaceType::ALL,
        )
        .map(|(surface, surface_origin)| {
            (
                surface,
                SurfacePlacement::delivery_origin(point, point_in_window - surface_origin.to_f64()),
            )
        })
    }

    pub(super) fn window_bars_at(window: &WindowRecord, point: crate::model::Point) -> bool {
        window
            .content_picture()
            .is_some_and(|picture| picture.viewport.contains(point) && !picture.contains(point))
    }

    /// Computes seat focus origin and scale for `point`: implicit button grabs keep one origin
    /// across drags, so scaled windows receive the surface corner and scale factor (`1.0` for DnD
    /// grabs, which re-focus per motion).
    pub(super) fn seat_pointer_focus(
        &self,
        point: crate::model::Point,
        (surface, origin): (WlSurface, SmithayPoint<f64, Logical>),
    ) -> PointerFocusSignature<WlSurface> {
        let scale = if self.active_drag.is_some() {
            1.0
        } else {
            self.surface_shown_scale(&surface)
        };
        let origin = if scale == 1.0 {
            (origin.x, origin.y)
        } else {
            (
                point.x - (point.x - origin.x) * scale,
                point.y - (point.y - origin.y) * scale,
            )
        };
        PointerFocusSignature {
            surface,
            origin,
            scale,
        }
    }

    /// How many desktop pixels one of a surface's own is shown as: the factor
    /// of the fitted picture it belongs to — its window's own surface tree, a
    /// popup of it or a menu its X server placed above it — and one otherwise.
    pub(super) fn surface_shown_scale(&self, surface: &WlSurface) -> f64 {
        self.window_drawing(surface)
            .and_then(|id| self.windows.iter().find(|window| window.id == id))
            .map_or(1.0, |window| window.placement().scale)
    }

    /// Returns a pointer-constraint candidate only when policy permits, the pointer is on a
    /// surface, and that surface is the keyboard-focused window—preserving keyboard focus switching
    /// as the user's escape hatch.
    pub(super) fn pointer_constraint_candidate(&self) -> Option<PointerConstraintCandidate> {
        if self.desktop.manifest.policy.pointer_constraints
            != PointerConstraintPolicy::FocusedWindow
        {
            return None;
        }
        let surface = self
            .pointer
            .current_focus()
            .map(WlSurface::from)
            .filter(Resource::is_alive)?;
        let focused_window = self.focused_window?;
        if self.window_client_is_controlled(focused_window) {
            return None;
        }
        let window = self.windows.iter().find(|window| {
            window.id == focused_window && window.presented() && window.draws(&surface)
        })?;
        let placement = window.placement();
        Some(PointerConstraintCandidate {
            surface,
            origin: SmithayPoint::from((
                placement.origin.x.round() as i32,
                placement.origin.y.round() as i32,
            )),
            bounds: window.content_picture().map_or_else(
                || window.client_rectangle(),
                |picture| picture.inner_rectangle(),
            ),
            scale: placement.scale,
        })
    }

    fn client_backpressure_for(
        &self,
        surface: &WlSurface,
    ) -> Option<Arc<WaylandClientBackpressure>> {
        wayland_client::backpressure_for_resource(&self.client_backpressure, surface)
    }

    pub(super) fn set_client_diagnostic_pid(&self, client: &ClientId, pid: u32) {
        if let Some(backpressure) = wayland_client::backpressure_for_client(
            &self.client_backpressure,
            &self.display_handle,
            client,
        ) {
            backpressure.set_peer_pid(pid);
        }
    }

    fn deliver_relative_pointer_motion_now(
        &mut self,
        focus: &PointerFocusSignature<WlSurface>,
        motion: RelativePointerMotion,
    ) {
        // The hand's motion is in desktop pixels, and the focus divides it by
        // the scale its surface is shown at, as it does every position.
        let pointer = self.pointer.clone();
        pointer.relative_motion(
            self,
            Some((
                input_delivery::PointerFocusTarget::shown_at(focus.surface.clone(), focus.scale),
                SmithayPoint::from(focus.origin),
            )),
            &RelativeMotionEvent {
                delta: SmithayPoint::from((motion.dx, motion.dy)),
                delta_unaccel: SmithayPoint::from((
                    motion.dx_unaccelerated,
                    motion.dy_unaccelerated,
                )),
                utime: motion.micros,
            },
        );
    }

    /// Sends relative motion along the last delivered focus (without hit-testing, as locked
    /// pointers don't move); coalesces deltas in one bounded slot under socket backpressure and
    /// returns whether `pointer.frame` must be emitted.
    pub(super) fn deliver_relative_pointer_motion(
        &mut self,
        motion: RelativePointerMotion,
    ) -> bool {
        // A held pointer is resting as far as every program can tell, and a
        // hand's motion reported beside it would say otherwise.
        if self.pointer_route_held() {
            return false;
        }
        let Some(focus) = self
            .last_pointer_delivery
            .as_ref()
            .and_then(|delivery| delivery.focus.clone())
            .filter(|focus| Resource::is_alive(&focus.surface))
        else {
            return false;
        };
        let retain = self
            .client_backpressure_for(&focus.surface)
            .is_some_and(|backpressure| backpressure.retain_pointer_motion());
        if retain {
            match self.pending_relative_pointer_motion.as_mut() {
                Some(pending) if pending.focus.surface == focus.surface => {
                    pending.focus = focus;
                    let mut accumulated = Some(pending.motion);
                    RelativePointerMotion::accumulate(&mut accumulated, motion);
                    pending.motion = accumulated.unwrap();
                }
                Some(_) => {
                    self.flush_pending_pointer_motion(true);
                    self.pending_relative_pointer_motion =
                        Some(PendingRelativePointerMotion { focus, motion });
                }
                None => {
                    self.pending_relative_pointer_motion =
                        Some(PendingRelativePointerMotion { focus, motion });
                }
            }
            return false;
        }
        let motion = if let Some(pending) = self.pending_relative_pointer_motion.take() {
            if pending.focus.surface == focus.surface {
                let mut accumulated = Some(pending.motion);
                RelativePointerMotion::accumulate(&mut accumulated, motion);
                accumulated.unwrap()
            } else {
                if Resource::is_alive(&pending.focus.surface) {
                    self.deliver_relative_pointer_motion_now(&pending.focus, pending.motion);
                    let pointer = self.pointer.clone();
                    pointer.frame(self);
                }
                motion
            }
        } else {
            motion
        };
        self.deliver_relative_pointer_motion_now(&focus, motion);
        true
    }

    pub(super) fn synchronize_pointer_focus(
        &mut self,
        time: u32,
        change: PointerRouteChange,
    ) -> bool {
        // The data-device grab owns pointer routing while it is live, but the
        // compositor still owns every cursor-associated surface's output and
        // scale announcements.
        self.synchronize_client_dnd_icon_output(false);
        self.synchronize_client_cursor_surface_output(false);
        let location = self.pointer_positions.input;
        let pointer = self.pointer.clone();
        let mut actual_focus = pointer.current_focus().map(WlSurface::from);
        if actual_focus.as_ref().is_some_and(|surface| {
            self.retains_background_focus(surface)
                || self.window_drawing(surface).is_some_and(|id| {
                    !self.desktop_appearance.gpu_scene.accepts_window_input(id)
                        || self.window_id_pointer_owned_by_desktop(id)
                })
        }) {
            self.flush_pending_pointer_motion(true);
            let buttons = std::mem::take(&mut self.pressed_pointer_buttons);
            self.held_pointer_presses.clear();
            for button in &buttons {
                if !self.modal_pointer_buttons.contains(button) {
                    self.modal_pointer_buttons.push(*button);
                }
            }
            self.pressed_pointer_origin = None;
            if pointer.is_grabbed() {
                pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
            }
            // The leave callback releases the client's logical buttons. Clear
            // Smithay's physical button state with no focus, so neither that
            // client nor the destination receives a second, unmatched release.
            pointer.motion(
                self,
                None,
                &SeatMotionEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    location: (location.x, location.y).into(),
                },
            );
            for button in buttons {
                pointer.button(
                    self,
                    &SeatButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time,
                        button,
                        state: ButtonState::Released,
                    },
                );
            }
            actual_focus = pointer.current_focus().map(WlSurface::from);
        }
        // The generation is holding the pointer still for the program it is
        // on: whatever the hand does, that program goes on seeing it resting
        // where it last did, and nothing else is told it arrived.
        if self.pointer_route_held() {
            return false;
        }
        let seat_holds_a_surface = actual_focus.as_ref().is_some_and(Resource::is_alive);
        // Asked before the hit test rather than after it: what a held press is
        // owed does not depend on what is under the pointer, and a drag is
        // answered by the generation on every frame it lasts.
        if !pointer_route_may_move(
            change,
            !self.pressed_pointer_buttons.is_empty(),
            seat_holds_a_surface,
        ) {
            return false;
        }
        // Withholds physical pointer focus/hover from agent-controlled windows so stray physical
        // motion doesn't move highlights under the agent's pointer; physical presses still reclaim
        // control via `controlled_window_at`.
        let focus = self.drag_focus(self.pointer_focus_at(location));
        let focus = focus.filter(|(surface, _)| {
            !self.retains_background_focus(surface)
                && (!self.any_window_is_controlled()
                    || !self
                        .window_drawing(surface)
                        .is_some_and(|window| self.window_client_is_controlled(window)))
        });
        // Only checks `held_press_keeps_its_route` when a held press resolves to a different
        // surface, avoiding an extra resting-point hit test on ordinary motion.
        if let Some(origin) = self.pressed_pointer_origin.filter(|_| seat_holds_a_surface) {
            let candidate = focus.as_ref().map(|(surface, _)| surface);
            if candidate != actual_focus.as_ref()
                && held_press_keeps_its_route(
                    candidate,
                    self.pointer_focus_at(origin)
                        .as_ref()
                        .map(|(surface, _)| surface),
                )
            {
                return false;
            }
        }
        let requested = PointerDeliverySignature {
            location,
            focus: focus
                .clone()
                .map(|hit| self.seat_pointer_focus(location, hit)),
        };
        let requested_focus = requested.focus.as_ref().map(|focus| &focus.surface);
        self.reconcile_retained_pointer(requested_focus, time);
        if pointer_delivery_is_redundant(
            self.last_pointer_delivery.as_ref(),
            actual_focus.as_ref(),
            &requested,
            pointer.is_grabbed(),
        ) {
            self.pending_pointer_motion = None;
            return false;
        }

        // Focus transitions are non-replaceable protocol state: flush pending motion to the old
        // focus before emitting leave/enter, keeping popup-grab transitions out of coalescing.
        if actual_focus.as_ref() != requested_focus {
            self.flush_pending_pointer_motion(true);
            // Close the old focus's relative-motion frame before emitting leave: Xwayland ignores
            // frames after leave and would otherwise defer the departing delta onto the next enter,
            // displacing its next click.
            pointer.frame(self);
            self.deliver_pointer_motion(PendingPointerMotion {
                delivery: requested,
                time,
            });
            return true;
        }

        let retain = requested_focus
            .and_then(|surface| self.client_backpressure_for(surface))
            .is_some_and(|backpressure| backpressure.retain_pointer_motion());
        let newest = PendingPointerMotion {
            delivery: requested,
            time,
        };
        if let Some(delivery) =
            coalesce_pointer_motion(&mut self.pending_pointer_motion, newest, retain)
        {
            self.deliver_pointer_motion(delivery);
            true
        } else {
            false
        }
    }

    fn deliver_pointer_motion(&mut self, pending: PendingPointerMotion) {
        let focus = pending.delivery.focus.as_ref().map(|focus| {
            (
                input_delivery::PointerFocusTarget::shown_at(focus.surface.clone(), focus.scale),
                SmithayPoint::from(focus.origin),
            )
        });
        let location = pending.delivery.location;
        if let Some(focus) = &pending.delivery.focus {
            note_input_delivered(&focus.surface, InputKind::Motion);
        }
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            focus,
            &SeatMotionEvent {
                location: SmithayPoint::from((location.x, location.y)),
                serial: SERIAL_COUNTER.next_serial(),
                time: pending.time,
            },
        );
        pointer.frame(self);
        self.last_pointer_delivery = Some(pending.delivery);
    }

    /// Re-sends the newest pending or last-delivered pointer position to `surface` if it still
    /// holds focus, so a client whose surface-relative layout changed can re-evaluate it.
    pub(super) fn redeliver_pointer_to(&mut self, surface: &WlSurface) {
        let on = |delivery: &PointerDeliverySignature<WlSurface>| {
            delivery
                .focus
                .as_ref()
                .is_some_and(|focus| root_surface(&focus.surface) == *surface)
        };
        if self
            .pending_pointer_motion
            .as_ref()
            .is_some_and(|pending| on(&pending.delivery))
        {
            self.flush_pending_pointer_motion(true);
            return;
        }
        let seat_holds_it = self
            .pointer
            .current_focus()
            .is_some_and(|focus| root_surface(&focus.0) == *surface);
        if self.pending_pointer_motion.is_some() || !seat_holds_it {
            return;
        }
        let Some(delivery) = self
            .last_pointer_delivery
            .clone()
            .filter(|delivery| on(delivery))
            .filter(|delivery| {
                delivery
                    .focus
                    .as_ref()
                    .is_some_and(|focus| Resource::is_alive(&focus.surface))
            })
        else {
            return;
        };
        self.deliver_pointer_motion(PendingPointerMotion { delivery, time: 0 });
    }

    /// Flushes retained pointer and relative motion before non-replaceable events; Wayland button
    /// events carry no coordinates and use the most recent enter/motion position.
    pub(super) fn flush_pending_pointer_motion(&mut self, forced: bool) {
        let pending_relative = self.pending_relative_pointer_motion.take();
        let pending_absolute = self.pending_pointer_motion.take();
        if pending_relative.is_none() && pending_absolute.is_none() {
            return;
        }
        if forced {
            let surface = pending_absolute
                .as_ref()
                .and_then(|pending| pending.delivery.focus.as_ref().map(|focus| &focus.surface))
                .or_else(|| {
                    pending_relative
                        .as_ref()
                        .map(|pending| &pending.focus.surface)
                });
            if let Some(backpressure) =
                surface.and_then(|surface| self.client_backpressure_for(surface))
            {
                backpressure.note_forced_pointer_catchup();
            }
        }
        let relative_surface = if let Some(pending) = pending_relative {
            if Resource::is_alive(&pending.focus.surface) {
                self.deliver_relative_pointer_motion_now(&pending.focus, pending.motion);
                Some(pending.focus.surface)
            } else {
                None
            }
        } else {
            None
        };
        let mut relative_unframed = relative_surface.is_some();
        let absolute_target = pending_absolute
            .as_ref()
            .and_then(|pending| pending.delivery.focus.as_ref().map(|focus| &focus.surface));
        if relative_unframed && absolute_target != relative_surface.as_ref() {
            let pointer = self.pointer.clone();
            pointer.frame(self);
            relative_unframed = false;
        }
        if let Some(pending) = pending_absolute {
            if pending
                .delivery
                .focus
                .as_ref()
                .is_none_or(|focus| Resource::is_alive(&focus.surface))
            {
                self.deliver_pointer_motion(pending);
                relative_unframed = false;
            }
        }
        if relative_unframed {
            let pointer = self.pointer.clone();
            pointer.frame(self);
        }
    }

    /// Sends exactly one retained catch-up once its client has drained below
    /// the low-water mark, even if the physical pointer has stopped moving.
    pub(super) fn recover_pointer_motion_from_backpressure(&mut self) {
        if self.pending_pointer_motion.is_none() && self.pending_relative_pointer_motion.is_none() {
            return;
        }
        let surface = self
            .pending_pointer_motion
            .as_ref()
            .and_then(|pending| pending.delivery.focus.as_ref().map(|focus| &focus.surface))
            .or_else(|| {
                self.pending_relative_pointer_motion
                    .as_ref()
                    .map(|pending| &pending.focus.surface)
            });
        let Some(surface) = surface else {
            self.flush_pending_pointer_motion(false);
            return;
        };
        if !Resource::is_alive(surface) {
            self.pending_pointer_motion = None;
            self.pending_relative_pointer_motion = None;
            return;
        }
        let drained = self
            .client_backpressure_for(surface)
            .is_none_or(|backpressure| backpressure.pointer_pressure_has_drained());
        if drained {
            self.flush_pending_pointer_motion(false);
        }
    }

    pub(super) fn pointer_focused_window(&self) -> Option<u64> {
        self.window_drawing(&self.pointer.current_focus()?.0)
    }

    pub(super) fn window_drawing(&self, surface: &WlSurface) -> Option<u64> {
        let mut surface = root_surface(surface);
        // A popup is not a subsurface of the window it belongs to; xdg-shell
        // records that parent in the popup's own role instead, so a press
        // inside a menu still names the window the menu came from.
        if let Some(popup) = self.popups.find_popup(&surface) {
            surface = find_popup_root_surface(&popup).ok()?;
        }
        self.windows
            .iter()
            .find(|window| window.presented() && window.draws(&surface))
            .map(|window| window.id)
            // An X11 menu is a window of its own server rather than a child of
            // the window it came out of, so a press inside one names the
            // window the broker draws it above.
            .or_else(|| self.override_redirect_owner(&surface))
    }

    /// Hit-tests controlled windows excluded from physical pointer focus, so a physical click on
    /// one can reclaim control from the agent.
    pub(super) fn controlled_window_at(&self, point: crate::model::Point) -> Option<u64> {
        if !self.any_window_is_controlled() {
            return None;
        }
        let (surface, _) = self.pointer_focus_at(point)?;
        let window = self.window_drawing(&surface)?;
        self.window_client_is_controlled(window).then_some(window)
    }

    pub(super) fn override_redirect_owner(&self, surface: &WlSurface) -> Option<u64> {
        let instance = self.xwayland.iter().find(|instance| {
            instance
                .override_redirect
                .iter()
                .any(|candidate| candidate.wl_surface().as_ref() == Some(surface))
        })?;
        self.topmost_x11_window(instance.xwm.as_ref().map(X11Wm::id))
    }

    pub(super) fn synchronize_window_focus(&mut self, requested: Option<u64>) {
        // Withholds focus from hidden (`!presentation.shown`) windows, but intentionally allows
        // unmapped fresh windows (`!mapped`) to receive focus so early typing reaches them.
        let focused_window = requested.filter(|requested| {
            self.windows.iter().any(|window| {
                window.id == *requested && window.shell.alive() && window.presentation.shown
            })
        });
        let focus = focused_window
            .filter(|id| {
                !self.window_client_is_controlled(*id)
                    && self.desktop_appearance.gpu_scene.accepts_window_input(*id)
            })
            .and_then(|focused_window| {
                self.windows
                    .iter()
                    .find(|window| {
                        window.id == focused_window
                            && window.shell.alive()
                            && !self.window_client_is_controlled(window.id)
                            && self
                                .desktop_appearance
                                .gpu_scene
                                .accepts_window_input(window.id)
                    })
                    .and_then(|window| window.shell.keyboard_focus_target())
            });

        // A popup may keep nested menu focus while its root stays selected,
        // but cannot veto the desktop's deliberate transfer to another root.
        // Independent remote seats retain their own popup/input authority.
        if self
            .physical_popup_grab
            .as_ref()
            .is_some_and(|(root, grab)| Some(*root) != focused_window || grab.has_ended())
        {
            let (_, mut grab) = self.physical_popup_grab.take().unwrap();
            grab.ungrab(PopupUngrabStrategy::All);
            let serial = grab.serial();
            let previous = grab.previous_serial().unwrap_or(serial);
            let keyboard = self.keyboard.clone();
            if keyboard.has_grab(serial) || keyboard.has_grab(previous) {
                keyboard.unset_grab(self);
            }
            let pointer = self.pointer.clone();
            if pointer.has_grab(serial) || pointer.has_grab(previous) {
                pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), 0);
            }
        }
        if self.keyboard_delivery.lease.is_some_and(|lease| {
            self.keyboard_delivery
                .observed
                .requests
                .iter()
                .find(|request| request.id == lease.request)
                .is_none_or(|request| Some(request.window) != focused_window)
        }) {
            self.stop_keyboard_delivery(false, false);
        }
        self.reconcile_retained_input(focus.as_ref());
        for window in self.windows.iter().filter(|window| window.shell.alive()) {
            window.shell.declare_activated(
                Some(window.id) == focused_window
                    || self.window_is_controlled(window.id)
                    || window.presentation.retain_focus,
            );
            // Calling this for every alive window also coalesces a pending
            // generation-owned resize with the focus transition.
            window.shell.flush();
        }

        self.focused_window = focused_window;
        // A panel the desktop gave the keyboard — a launcher being typed
        // into — takes it from the window, which stays the focused one.
        let focus = self
            .focused_layer_surface_target()
            .map(KeyboardFocusTarget::Wayland)
            .or(focus);
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
        // After the focus itself, so the keys a launch was owed arrive at a
        // client that has already been told it holds the keyboard.
        self.deliver_keyboard_hold(focused_window);
    }

    fn keyboard_focus_target(&self) -> Option<KeyboardFocusTarget> {
        if let Some(panel) = self.focused_layer_surface_target() {
            return Some(KeyboardFocusTarget::Wayland(panel));
        }
        self.focused_window.and_then(|focused_window| {
            self.windows
                .iter()
                .find(|window| {
                    window.id == focused_window
                        && window.shell.alive()
                        && !self.window_client_is_controlled(window.id)
                        && self
                            .desktop_appearance
                            .gpu_scene
                            .accepts_window_input(window.id)
                })
                .and_then(|window| window.shell.keyboard_focus_target())
        })
    }

    /// Clears and immediately re-applies `keyboard_focus_target` to force a fresh
    /// `wl_keyboard.enter`, since setting an unchanged focus is a no-op.
    pub(super) fn restate_keyboard_focus(&mut self) {
        let Some(focus) = self.keyboard_focus_target() else {
            return;
        };
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        keyboard.set_focus(self, Some(focus), SERIAL_COUNTER.next_serial());
    }

    pub(super) fn window_menu_of(&self, surface: &WlSurface) -> Option<&WindowMenu> {
        self.window_menus.iter().find(|menu| {
            menu.data::<WindowMenuData>()
                .is_some_and(|data| &data.surface == surface)
        })
    }

    /// Returns client-declared window menu entries for a surface; returns empty if none requested
    /// or for X11 windows (which lack client-owned Wayland surfaces).
    fn declared_menu_entries(&self, window: &WindowRecord) -> Vec<WindowMenuEntry> {
        let Some(surface) = window.surface() else {
            return Vec::new();
        };
        self.window_menu_of(&surface)
            .and_then(WindowMenu::data::<WindowMenuData>)
            .map(|data| {
                data.entries
                    .lock()
                    .expect("window menu entries")
                    .committed
                    .clone()
            })
            .unwrap_or_default()
    }

    /// Dispatches a generation `WindowRequest` to a window's client; missing windows or
    /// stale/withdrawn menu entries are normal state-skew races and are silently ignored.
    pub(super) fn request_window(&mut self, id: u64, request: &WindowRequest) {
        let Some(window) = self
            .windows
            .iter()
            .find(|window| window.id == id && window.shell.alive())
        else {
            debug!(
                event = "window_request_dropped",
                window = id,
                reason = "gone"
            );
            return;
        };
        match request {
            // These resource operations need Runtime's peer-identity check
            // and are dispatched there, before ordinary shell messages.
            WindowRequest::Probe { .. } | WindowRequest::ForceQuit { .. } => {}
            WindowRequest::Close => {
                info!(
                    event = "window_close_requested",
                    application_id = window.application.as_deref().unwrap_or("unmanaged")
                );
                window.shell.request_close();
            }
            WindowRequest::ActivateMenuEntry { tag } => {
                // Only an entry the client is currently offering: a generation
                // must not be able to name a tag back to a client that has
                // since withdrawn it, or one it never declared at all.
                let Some(surface) = window.surface() else {
                    return;
                };
                let Some(menu) = self.window_menu_of(&surface) else {
                    debug!(
                        event = "window_menu_activation_dropped",
                        window = id,
                        reason = "no menu"
                    );
                    return;
                };
                let offered = menu.data::<WindowMenuData>().is_some_and(|data| {
                    data.entries
                        .lock()
                        .expect("window menu entries")
                        .committed
                        .iter()
                        .any(|entry| entry.tag == *tag)
                });
                if !offered {
                    debug!(
                        event = "window_menu_activation_dropped",
                        window = id,
                        reason = "not offered"
                    );
                    return;
                }
                menu.activated(*tag);
            }
        }
    }

    fn popup_root_window(&self, popup: &PopupSurface) -> Option<&WindowRecord> {
        let root = find_popup_root_surface(&PopupKind::Xdg(popup.clone())).ok()?;
        self.windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&root))
    }

    /// Constrains a popup inside its output using its positioner rules; subtracts intermediate
    /// parent popup offsets because positioner bounds are in the immediate parent surface's
    /// coordinates, preventing edge submenus from shifting off-screen.
    fn constrain_popup(&self, popup: &PopupSurface) {
        let Some(window) = self.popup_root_window(popup) else {
            return;
        };
        let Some(output) = popup_constraint_output(window.rectangle, &self.desktop_outputs) else {
            return;
        };
        let ancestors = get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        let target = popup_constraint_target(output, window.rectangle, ancestors);
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    /// Resolves a window's declared parent dynamically (clients may update `set_parent` or
    /// `WM_TRANSIENT_FOR` anytime), restricted to live managed windows in the same X server or
    /// Wayland connection (or live foreign import), never self.
    pub(super) fn declared_parent(&self, window: &WindowRecord) -> Option<u64> {
        let parent = match &window.shell {
            WindowShell::Xdg(toplevel) => {
                let surface = toplevel.parent()?;
                self.windows.iter().find(|record| {
                    matches!(&record.shell, WindowShell::Xdg(other) if other.wl_surface() == &surface)
                })
            }
            WindowShell::X11(x11) => {
                let transient_for = x11.is_transient_for()?;
                let server = x11.xwm_id();
                self.windows.iter().find(|record| {
                    matches!(&record.shell, WindowShell::X11(other)
                        if other.xwm_id() == server && other.window_id() == transient_for)
                })
            }
        }?;
        (parent.id != window.id
            && parent.shell.alive()
            && (!matches!(&window.shell, WindowShell::Xdg(_)) || parent.mapped))
            .then_some(parent.id)
    }

    /// Shows every window held back for the desktop to place it, because the
    /// desktop is not going to.
    pub(super) fn release_windows_awaiting_placement(&mut self) {
        let mut released = false;
        for window in &mut self.windows {
            if std::mem::take(&mut window.awaiting_placement) {
                if window.mapped {
                    window.record_shown();
                }
                released = true;
            }
        }
        if released {
            // As adopting a placement does: the windows now shown are routed
            // to the displays they stand on, scale and frame clock alike.
            self.synchronize_surface_scales();
            self.redraw_requested.everything();
            // A launched window shown only now can hear the keys kept for it.
            self.deliver_keyboard_hold(self.focused_window);
        }
    }

    /// Builds the generation snapshot, clearing `pointer_cursor_changed` (carried by this snapshot,
    /// avoiding a `forward_pointer_cursor_change` round trip) and resetting
    /// `announced_idle_inhibitors` when inhibitors change.
    pub(super) fn desktop_snapshot_for_generation(&mut self) -> DesktopState {
        self.pointer_cursor_changed = false;
        let state = self.desktop_snapshot();
        if self.announced_idle_inhibitors.as_ref() != Some(&state.idle_inhibitors) {
            self.announced_idle_inhibitors = None;
        }
        state
    }

    pub(super) fn desktop_snapshot(&self) -> DesktopState {
        // Reads current aggregate modifiers directly from XKB rather than queued per-key callback
        // state, keeping snapshot modifiers fresh before the next loop refresh.
        let modifiers = self.keyboard.modifier_state();
        let input_routing = crate::desktop_protocol::DesktopInputRouting {
            modifiers: ShortcutModifiers {
                ctrl: modifiers.ctrl,
                alt: modifiers.alt,
                shift: modifiers.shift,
                logo: modifiers.logo,
            },
            level_three: modifiers.iso_level3_shift,
            level_five: modifiers.iso_level5_shift,
            ..self.desktop_input_routing
        };
        DesktopState {
            remote_input: self
                .window_sessions
                .iter()
                .flat_map(|session| session.presentation(self))
                .chain(self.window_input_in_progress.iter().cloned())
                .collect(),
            schema: DESKTOP_STATE_SCHEMA,
            revision: self.state_revision,
            repository_catalog_id: self.desktop_repository_catalog_id.clone(),
            pointer: self.pointer_positions.generation,
            pointer_cursor: self.pointer_cursor,
            active_drag: self.active_drag,
            activity: self.physical_activity.snapshot(),
            keyboard: self.desktop_keyboard.clone(),
            input_routing,
            power: self.desktop_power.clone(),
            idle_inhibitors: self.idle_inhibitors(),
            outputs: self.desktop_outputs.clone(),
            displays: self.desktop_displays.clone(),
            disabled_displays: self.desktop_disabled_displays.clone(),
            display_change: self.desktop_display_change.clone(),
            windows: self
                .windows
                .iter()
                .filter(|window| window.shell.alive())
                .map(|window| DesktopWindow {
                    id: window.id,
                    rectangle: window.rectangle,
                    mapped: window.mapped,
                    application_id: window.application.clone(),
                    application_instance: window.application_instance,
                    external_parent_handles: match &window.shell {
                        WindowShell::Xdg(toplevel) => self
                            .exported_parent_handles
                            .iter()
                            .filter(|export| export.surface == *toplevel.wl_surface())
                            .take(MAX_WINDOW_PARENT_HANDLES)
                            .map(|export| format!("wayland:{}", export.handle))
                            .collect(),
                        WindowShell::X11(surface) => {
                            vec![format!("x11:{:x}", surface.window_id())]
                        }
                    },
                    launch_context: window.launch_context,
                    client_connection: window.client_connection,
                    client_app_id: window.shell.client_app_id(),
                    menu_entries: self.declared_menu_entries(window),
                    title: window.shell.title(),
                    decoration: window.shell.decoration(),
                    client_modal: self.client_modal(window),
                    parent: self.declared_parent(window),
                    arrival: window.arrival,
                    client_size: window.client_size,
                    size_limits: window.shell.size_limits(),
                    presentation: window.presentation,
                })
                .collect(),
            inlays: self
                .inlays
                .iter()
                .filter(|inlay| inlay.layer.is_none())
                .map(|inlay| DesktopInlay {
                    id: inlay.id,
                    role: inlay.role.clone(),
                    mapped: inlay.mapped,
                    placement: inlay.placement,
                })
                .collect(),
            layer_surfaces: self.desktop_layer_surfaces(),
            focused_layer_surface: self.focused_layer_surface,
            desktop_tools: self.desktop_tools.state(),
            open_path_links: self.open_path_links.clone(),
            captures: self.desktop_captures.clone(),
            clipboard_history: self.clipboard_history.entries(),
            service_sockets: self.desktop_service_sockets.clone(),
            application_session_control: self.desktop_application_session_control.clone(),
            focused_window: self.focused_window,
            target_geometry: self.observed_target_geometry(),
            theme_access: self.desktop_theme_access.clone(),
            keyboard_hold: self.keyboard_hold.declared(),
            claimed_pointer_buttons: self.claimed_pointer_buttons.clone(),
            claimed_swipe_fingers: self.claimed_swipe_fingers.clone(),
            pointer_hold: self.pointer_hold,
            pointer_borrowed: self.pointer_borrowed,
            input_access: self.input_access,
            keyboard_delivery: self.keyboard_delivery.lease,
            keyboard_delivery_state: self.keyboard_delivery.observed.clone(),
            appearance: {
                let mut appearance = self.desktop_appearance.clone();
                if self.retained_scene_history.visible_reset_requested() {
                    appearance.gpu_scene.retained_scene = None;
                }
                if self.retained_scene_history.capture_reset_requested() {
                    appearance.gpu_scene.capture_retained_scene = None;
                }
                appearance
            },
            scene: self.desktop_scene.clone(),
            scene_rasters: self.desktop_scene_rasters.clone(),
            scene_id: self.desktop_scene_id,
            // A state the broker holds is never a splice: what it is showing
            // is whole compositions, and a splice is only ever the shorthand
            // one response travels as.
            scene_splice: None,
            scene_raster_splice: None,
            capture_scene: self.desktop_capture_scene.clone(),
            capture_scene_rasters: self.desktop_capture_scene_rasters.clone(),
            capture_scene_id: self.desktop_capture_scene_id,
            capture_scene_splice: None,
            capture_scene_raster_splice: None,
            capture_scene_plane: self.desktop_capture_scene_plane,
            background: self.desktop_background.clone(),
            background_rasters: self.desktop_background_rasters.clone(),
            background_id: self.desktop_background_id,
            background_splice: None,
            background_raster_splice: None,
            // The generation's private state is the generation's own: it
            // lives in that process, and a restore that needs it asks the
            // standing generation to export it (`desktop_snapshot_for_restore`).
            generation_state: serde_json::Value::Null,
            prepared_executables: self.desktop_prepared_executables.clone(),
            background_work_unavailable: self.desktop_background_work_unavailable.clone(),
            persistent_state: self.desktop_persistent_state.clone(),
            // The wake-up a generation wants is its answer to the desktop it
            // is handed, never part of the desktop itself, so the broker keeps
            // it in its own timer rather than in the state it snapshots.
            wake_after_micros: None,
        }
    }
}

/// Holds DMA-BUF commits on the event loop until GPU rendering finishes (via `linux-drm-syncobj-v1`
/// acquire point, or implicit fence fallback), preventing browsers/GPU clients from flashing stale
/// rotation buffers; SHM and bufferless commits skip.
fn hold_commit_until_the_client_finished_drawing(
    state: &mut WaylandState,
    display: &DisplayHandle,
    surface: &WlSurface,
) {
    let Some(client) = surface.client() else {
        return;
    };
    let buffer = compositor::with_states(surface, |states| {
        match states
            .cached_state
            .get::<SurfaceAttributes>()
            .pending()
            .buffer
            .as_ref()
        {
            Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).ok().cloned(),
            _ => None,
        }
    });
    let Some(dmabuf) = buffer else {
        return;
    };
    let output_key = state.performance_output_key_for_surface(surface);
    let acquire = compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<DrmSyncobjCachedState>()
            .pending()
            .acquire_point
            .clone()
    });
    if let Some(acquire) = acquire {
        if !acquire.is_valid() {
            return;
        }
        record_surface_counter(Counter::DmabufCommitsExplicit, output_key.as_deref());
        state.record_x_server_dmabuf_commit(&client, true);
        if acquire.is_signaled() {
            record_surface_counter(
                Counter::ExplicitAcquireAlreadySignaled,
                output_key.as_deref(),
            );
            return;
        }
        // Charges the held update's eventfd to the client's descriptor quota until signalled or
        // surface destruction; exceeding the quota disconnects the client before the buffer can be
        // read.
        let Some(charge) = state.admit_descriptor(&client, KeptDescriptor::HeldUpdate) else {
            return;
        };
        match acquire.eventfd() {
            Ok(wake) => {
                let (blocker, source, mut release) = acquire_wait(&wake);
                let released = move || {
                    let _held = &charge;
                    release()
                };
                match hold_commit(
                    &state.loop_handle,
                    surface,
                    client.clone(),
                    blocker,
                    source,
                    released,
                ) {
                    Ok(()) => {
                        compositor::with_states(surface, |states| {
                            states.data_map.insert_if_missing(HeldAcquires::default);
                            states.data_map.get::<HeldAcquires>().unwrap().keep(&wake);
                        });
                        record_surface_counter(
                            Counter::ExplicitAcquireWaits,
                            output_key.as_deref(),
                        );
                        return;
                    }
                    Err(error) => {
                        record_surface_counter(
                            Counter::ExplicitAcquireWaitSetupFailures,
                            output_key.as_deref(),
                        );
                        warn!(event = "explicit_sync_wait_source_failed", %error);
                    }
                }
            }
            Err(error) => {
                record_surface_counter(
                    Counter::ExplicitAcquireWaitSetupFailures,
                    output_key.as_deref(),
                );
                warn!(event = "explicit_sync_wait_unavailable", %error);
            }
        }
        match hold_explicit_commit_with_worker(
            state,
            surface,
            client.clone(),
            acquire,
            output_key.clone(),
        ) {
            Ok(()) => {
                record_surface_counter(Counter::ExplicitAcquireFallbackWaits, output_key.as_deref())
            }
            Err(error) => {
                // Never fail open when a named acquire point cannot be waited on: disconnect the
                // client rather than sampling an unfinished buffer.
                error!(event = "explicit_sync_wait_failed", %error);
                terminate_unwaitable_explicit_sync_client(display, surface, &client, error);
            }
        }
        return;
    }
    record_surface_counter(Counter::DmabufCommitsImplicit, output_key.as_deref());
    state.record_x_server_dmabuf_commit(&client, false);
    // Note: `dmabuf.generate_blocker(READ)` polling readable is normal and ambiguous—both a
    // signalled implicit fence and a buffer with no reservation fence poll readable (see
    // `Counter::ImplicitAcquirePollReady`).
    match dmabuf.generate_blocker(Interest::READ) {
        Ok((blocker, source)) => {
            match hold_commit(&state.loop_handle, surface, client, blocker, source, || {
                Ok(())
            }) {
                Ok(()) => {
                    record_surface_counter(Counter::ImplicitAcquireWaits, output_key.as_deref())
                }
                Err(error) => {
                    // Implicit sync intentionally fails open on poll setup failure rather than
                    // freezing clients on drivers lacking DMA-BUF poll integration.
                    record_surface_counter(
                        Counter::ImplicitAcquireWaitSetupFailures,
                        output_key.as_deref(),
                    );
                    warn!(event = "implicit_sync_wait_source_failed", %error);
                }
            }
        }
        Err(_) => record_surface_counter(Counter::ImplicitAcquirePollReady, output_key.as_deref()),
    }
}

pub(super) const MAX_EXPLICIT_SYNC_FALLBACK_WORKERS: usize = 4;

// Bounds withdrawal latency in the exceptional kernel-wait fallback, not
// the frame: a valid unsignalled acquire point keeps waiting indefinitely.
pub(super) const EXPLICIT_ACQUIRE_WITHDRAWAL_INTERVAL: Duration = Duration::from_millis(100);

pub(super) fn wait_explicit_acquire(
    mut valid: impl FnMut() -> bool,
    mut wait: impl FnMut(i64) -> io::Result<()>,
) -> io::Result<()> {
    // DRM waits require an absolute `CLOCK_MONOTONIC` deadline (`with_kernel_deadlines`), not
    // desktop behaviour time; timeouts only re-check point validity.
    let answered = crate::clock::with_kernel_deadlines(
        EXPLICIT_ACQUIRE_WITHDRAWAL_INTERVAL,
        &mut valid,
        |deadline| wait(deadline.syscall_nanos()),
    );
    explicit_acquire_answer(answered, valid)
}

#[cfg(test)]
pub(super) fn wait_explicit_acquire_on(
    clock: impl FnMut() -> Duration,
    mut valid: impl FnMut() -> bool,
    mut wait: impl FnMut(i64) -> io::Result<()>,
) -> io::Result<()> {
    let answered = crate::clock::with_kernel_deadlines_on(
        clock,
        EXPLICIT_ACQUIRE_WITHDRAWAL_INTERVAL,
        &mut valid,
        |deadline| wait(deadline.syscall_nanos()),
    );
    explicit_acquire_answer(answered, valid)
}

/// A withdrawn acquire point ends the wait, before or after its last answer.
fn explicit_acquire_answer(
    answered: Option<io::Result<()>>,
    mut valid: impl FnMut() -> bool,
) -> io::Result<()> {
    match answered {
        Some(result) if valid() => result,
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

#[derive(Debug)]
pub(super) struct ExplicitSyncFallbackPermit {
    active: Arc<AtomicUsize>,
}

impl ExplicitSyncFallbackPermit {
    pub(super) fn reserve(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < MAX_EXPLICIT_SYNC_FALLBACK_WORKERS).then_some(current + 1)
            })
            .ok()?;
        Some(Self {
            active: Arc::clone(active),
        })
    }
}

impl Drop for ExplicitSyncFallbackPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug)]
pub(super) struct ExplicitSyncFallbackBlocker {
    pub(super) released: Arc<AtomicBool>,
}

impl Blocker for ExplicitSyncFallbackBlocker {
    fn state(&self) -> BlockerState {
        if self.released.load(Ordering::Acquire) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

/// Fallback worker wait when `acquire.eventfd()` transiently fails; the global requires eventfd
/// support, so this is exceptional and ensures transient failures never sample unfinished buffers.
fn hold_explicit_commit_with_worker(
    state: &mut WaylandState,
    surface: &WlSurface,
    client: Client,
    acquire: DrmSyncPoint,
    output_key: Option<String>,
) -> std::result::Result<(), String> {
    let permit = ExplicitSyncFallbackPermit::reserve(&state.explicit_sync_fallback_workers)
        .ok_or_else(|| "the bounded explicit-sync fallback worker set is full".to_owned())?;
    let (ping, source) = make_ping().map_err(|error| error.to_string())?;
    let result = Arc::new(Mutex::new(None::<io::Result<()>>));
    let loop_result = Arc::clone(&result);
    let released = Arc::new(AtomicBool::new(false));
    let loop_released = Arc::clone(&released);
    let loop_client = client.clone();
    let loop_surface = surface.clone();
    let loop_output_key = output_key.clone();
    let loop_acquire = acquire.clone();
    let token = state
        .loop_handle
        .insert_source(source, move |(), _, runtime| {
            let result = loop_result
                .lock()
                .ok()
                .and_then(|mut result| result.take())
                .unwrap_or_else(|| {
                    Err(io::Error::other(
                        "explicit-sync fallback worker returned no result",
                    ))
                });
            match result {
                Ok(()) => {
                    loop_released.store(true, Ordering::Release);
                    if loop_surface.is_alive() {
                        let display = runtime.wayland.display_handle.clone();
                        runtime
                            .wayland
                            .client_compositor_state(&loop_client)
                            .blocker_cleared(&mut runtime.wayland, &display);
                    }
                }
                Err(error) if !loop_acquire.is_valid() => {
                    loop_released.store(true, Ordering::Release);
                    let display = runtime.wayland.display_handle.clone();
                    runtime
                        .wayland
                        .client_compositor_state(&loop_client)
                        .blocker_cleared(&mut runtime.wayland, &display);
                    let _ = error;
                }
                Err(error) => {
                    record_surface_counter(
                        Counter::ExplicitAcquireWaitSetupFailures,
                        loop_output_key.as_deref(),
                    );
                    let display = runtime.wayland.display_handle.clone();
                    terminate_unwaitable_explicit_sync_client(
                        &display,
                        &loop_surface,
                        &loop_client,
                        error.to_string(),
                    );
                }
            }
        })
        .map_err(|error| error.error.to_string())?;

    let worker_result = Arc::clone(&result);
    let worker = thread::Builder::new()
        .name("seeddesk-syncobj-wait".to_owned())
        .spawn(move || {
            let waited =
                wait_explicit_acquire(|| acquire.is_valid(), |deadline| acquire.wait(deadline));
            if let Ok(mut result) = worker_result.lock() {
                *result = Some(waited);
            }
            ping.ping();
            drop(permit);
        });
    if let Err(error) = worker {
        state.loop_handle.remove(token);
        return Err(format!("start explicit-sync fallback worker: {error}"));
    }
    compositor::add_blocker(surface, ExplicitSyncFallbackBlocker { released });
    Ok(())
}

fn terminate_unwaitable_explicit_sync_client(
    display: &DisplayHandle,
    surface: &WlSurface,
    client: &Client,
    error: impl Into<String>,
) {
    client.kill(
        display,
        ProtocolError {
            code: 0,
            object_id: surface.id().protocol_id(),
            object_interface: WlSurface::interface().name.to_owned(),
            message: format!(
                "the compositor could not honor this surface's explicit acquire point: {}",
                error.into()
            ),
        },
    );
}

/// Creates the blocker and loop source for `wake`; the source drops and closes the eventfd on first
/// write, whether signalled by the kernel or woken by `HeldAcquires::wake_all` on surface
/// destruction.
fn acquire_wait(
    wake: &Arc<OwnedFd>,
) -> (
    ExplicitSyncFallbackBlocker,
    Generic<Arc<OwnedFd>>,
    impl FnMut() -> io::Result<PostAction>,
) {
    let released = Arc::new(AtomicBool::new(false));
    let blocker = ExplicitSyncFallbackBlocker {
        released: Arc::clone(&released),
    };
    let source = Generic::new(Arc::clone(wake), Interest::READ, Mode::Level);
    (blocker, source, move || {
        released.store(true, Ordering::Release);
        Ok(PostAction::Remove)
    })
}

/// Tracks weak eventfds for a surface's held commits; the kernel never signals unsubmitted points
/// even after timeline free, so surface destruction must call `wake_all`.
#[derive(Default)]
struct HeldAcquires(std::cell::RefCell<Vec<Weak<OwnedFd>>>);

impl HeldAcquires {
    fn keep(&self, wake: &Arc<OwnedFd>) {
        let mut held = self.0.borrow_mut();
        held.retain(|wake| wake.strong_count() > 0);
        held.push(Arc::downgrade(wake));
    }

    fn wake_all(&self) {
        for wake in self.0.take().iter().filter_map(Weak::upgrade) {
            let value = 1_u64.to_ne_bytes();
            // SAFETY: a live descriptor and the eight bytes an eventfd takes.
            let written =
                unsafe { libc::write(wake.as_raw_fd(), value.as_ptr().cast(), value.len()) };
            if written < 0 {
                let error = io::Error::last_os_error();
                warn!(event = "held_commit_wake_failed", %error);
            }
        }
    }
}

/// Must insert `source` into the event loop before adding `blocker` to `surface`: reversing the
/// order can leave the surface permanently blocked if the source insertion fails or fires
/// unmonitored.
fn hold_commit<S>(
    loop_handle: &LoopHandle<'static, Runtime>,
    surface: &WlSurface,
    client: Client,
    blocker: impl Blocker + Send + 'static,
    source: S,
    mut released: impl FnMut() -> S::Ret + 'static,
) -> std::result::Result<(), String>
where
    S: EventSource<Error = std::io::Error> + 'static,
{
    let inserted = loop_handle.insert_source(source, move |_, _, runtime| {
        let answer = released();
        let display = runtime.wayland.display_handle.clone();
        runtime
            .wayland
            .client_compositor_state(&client)
            .blocker_cleared(&mut runtime.wayland, &display);
        answer
    });
    match inserted {
        Ok(_) => {
            compositor::add_blocker(surface, blocker);
            Ok(())
        }
        Err(error) => Err(error.error.to_string()),
    }
}

/// Invalid acquired buffers still owe callbacks, so the application can draw
/// a replacement. Return true once per surface's withdrawal episode.
fn return_invalid_acquire_callbacks(states: &compositor::SurfaceData) -> bool {
    let invalid = states
        .cached_state
        .get::<DrmSyncobjCachedState>()
        .current()
        .acquire_point
        .as_ref()
        .is_some_and(|point| !point.is_valid())
        && matches!(
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer,
            Some(BufferAssignment::NewBuffer(_))
        );
    if invalid {
        for callback in states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .frame_callbacks
            .drain(..)
        {
            callback.done(crate::clock::behaviour_monotonic().as_millis() as u32);
        }
    }
    states
        .data_map
        .insert_if_missing(|| InvalidAcquireNotified(AtomicBool::new(false)));
    let notified = &states.data_map.get::<InvalidAcquireNotified>().unwrap().0;
    if invalid {
        !notified.swap(true, Ordering::AcqRel)
    } else {
        if matches!(
            states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer,
            Some(BufferAssignment::NewBuffer(_))
        ) {
            notified.store(false, Ordering::Release);
        }
        false
    }
}

struct InvalidAcquireNotified(AtomicBool);

impl CompositorHandler for WaylandState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // An X server is a client the broker starts rather than accepts, so
        // Smithay owns its client data and carries the same state inside it.
        if let Some(xwayland) = client.get_data::<XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("every other SeedDesk client uses ClientState")
            .compositor
    }

    /// Installs the pre-commit sync hook here because every client surface—including
    /// Xwayland-created ones—passes through `new_surface`.
    fn new_surface(&mut self, surface: &WlSurface) {
        compositor::add_pre_commit_hook::<Self, _>(
            surface,
            hold_commit_until_the_client_finished_drawing,
        );
        compositor::add_destruction_hook::<Self, _>(surface, |state, surface| {
            compositor::with_states(surface, |states| {
                if let Some(held) = states.data_map.get::<HeldAcquires>() {
                    held.wake_all();
                }
                // Clones of the surface (for example in the colour-managed
                // decode cache) can outlive destruction, so release any cached
                // shared-memory texture immediately rather than waiting for
                // `SurfaceData` drop.
                smithay::backend::renderer::gles::forget_shm_texture_cache(states);
            });
            state.client_cursor_surface_destroyed(surface);
            state.revoke_exported_parent_surface(surface);
            let id = surface.id();
            for table in state.xwayland_shell_servers.values_mut() {
                table.forget_surface(&id);
            }
            state.xwayland_shell_unattributed.forget_surface(&id);
        });
        self.note_drag_bridge_surface(surface);
    }

    fn new_subsurface(&mut self, surface: &WlSurface, _parent: &WlSurface) {
        // Re-syncs the root tree's output and scale on subsurface creation: fractional-scale
        // objects may predate role assignment, integer-scale clients need child `wl_surface.enter`,
        // and pre-assembled subtrees need propagation.
        let root = root_surface(surface);
        let index = self.surface_output_index(&root);
        self.synchronize_surface_tree_scale(&root, index);
    }

    fn subsurface_nesting_limit_exceeded(&mut self, surface: &WlSurface) {
        let client = surface.client();
        let data = client
            .as_ref()
            .and_then(|client| client.get_data::<ClientState>());
        let application = data.and_then(|data| data.application.as_ref());
        let name = application
            .map(|application| application.application_id.clone())
            .or_else(|| {
                self.windows.iter().find_map(|window| {
                    (window.shell.surface().and_then(|surface| surface.client()) == client)
                        .then(|| window.shell.title())
                        .filter(|title| !title.is_empty())
                })
            })
            .unwrap_or_else(|| match data.and_then(|data| data.peer_pid) {
                Some(pid) => format!("Application (process {pid})"),
                None => "Application".to_owned(),
            });
        warn!(
            event = "subsurface_nesting_limit_exceeded",
            application = %name,
            pid = data.and_then(|data| data.peer_pid),
            limit = 256,
            "closing a client whose subsurface tree exceeds the supported nesting depth"
        );
        self.pending_client_events.push_from(
            client.as_ref().map(Client::id),
            DesktopEvent::OperationalNotice {
                summary: "Application was closed".to_owned(),
                // Keep the complete bounded client name in the longer body:
                // adding a suffix to a maximum-length title exceeds the
                // notification summary's sanity bound.
                body: format!(
                "{name} was closed because it nested its surfaces deeper than SeedDesk supports."
            ),
            },
        );
    }

    fn commit(&mut self, surface: &WlSurface) {
        performance::recorder().increment(Counter::SurfaceCommits);
        let committed_root = root_surface(surface);
        let old_dnd_damage = self
            .client_dnd_icon
            .as_ref()
            .filter(|icon| icon.surface == committed_root)
            .and_then(|_| self.client_dnd_icon_snapshot())
            .map(|icon| icon.rectangle);
        let old_cursor_damage = self
            .client_cursor_surface
            .as_ref()
            .filter(|cursor| cursor.surface == committed_root)
            .and_then(|_| self.visible_client_cursor_surface_snapshot())
            .map(|cursor| cursor.rectangle);
        // Parent commits also apply synchronized descendants. Return their
        // callbacks before the renderer consumes any invalid buffers.
        let mut lost_acquire = false;
        compositor::with_surface_tree_downward(
            surface,
            (),
            |_, _, _| compositor::TraversalAction::DoChildren(()),
            |_, states, _| {
                lost_acquire |= return_invalid_acquire_callbacks(states);
            },
            |_, _, _| true,
        );
        if lost_acquire {
            if let Some(window) = self
                .windows
                .iter()
                .find(|window| window.draws(&committed_root))
            {
                self.pending_client_events.push_from(
                    committed_root.client().map(|client| client.id()),
                    DesktopEvent::WindowFrameUnavailable { window: window.id },
                );
            }
        }
        // Release any cached shared-memory texture when this commit removes
        // the surface's buffer or replaces it with a non-shared-memory buffer.
        // Inspect the committed assignment before `on_commit_buffer_handler`
        // consumes it; `None` means the picture did not change.
        compositor::with_states(surface, |states| {
            let forget = match &states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .buffer
            {
                Some(BufferAssignment::Removed) => true,
                Some(BufferAssignment::NewBuffer(buffer)) => !matches!(
                    smithay::backend::renderer::buffer_type(buffer),
                    Some(smithay::backend::renderer::BufferType::Shm)
                ),
                None => false,
            };
            if forget {
                smithay::backend::renderer::gles::forget_shm_texture_cache(states);
            }
        });
        let shows_new_content = commit_shows_new_content(surface);
        on_commit_buffer_handler::<Self>(surface);
        self.note_source_color_commits(surface);
        self.popups.commit(surface);
        // An engine's candidate list grows and shrinks as it is typed into,
        // and where it fits depends on how large it now is.
        self.input_method_popup_committed(surface);
        if self
            .client_dnd_icon
            .as_ref()
            .is_some_and(|icon| icon.surface == committed_root)
        {
            // A new attach may change both the icon's pixels and its offset
            // from the pointer, so both the tree before and after the commit
            // are damaged just like a moving shell run.
            if let Some(rectangle) = old_dnd_damage {
                self.redraw_requested.region(rectangle);
            }
            if let Some(icon) = self.client_dnd_icon_snapshot() {
                self.redraw_requested.region(icon.rectangle);
            }
            return;
        }
        if self
            .client_cursor_surface
            .as_ref()
            .is_some_and(|cursor| cursor.surface == committed_root)
        {
            // Attaching a new buffer or changing a surface-tree offset can
            // alter both the cursor's pixels and its bounds without moving the
            // pointer. Damage the tree on both sides of the commit.
            if let Some(rectangle) = old_cursor_damage {
                self.redraw_requested.region(rectangle);
            }
            if let Some(cursor) = self.visible_client_cursor_surface_snapshot() {
                self.redraw_requested.region(cursor.rectangle);
            }
            return;
        }
        let newly_unmapped = self.note_xdg_window_unmap(surface);
        let newly_mapped = self.note_window_content(surface);
        self.note_window_redrawn(&committed_root);
        let is_inlay = self.inlay_of(surface).is_some();
        if is_inlay {
            self.layer_surface_committed(surface);
            self.note_inlay_content(surface);
        }
        // A cursor and a drag icon returned above: neither is a frame of any
        // window. Everything that reaches here is one, and is measured after
        // the commit that may have just made its window known.
        if shows_new_content {
            self.note_application_frame(surface);
        } else if newly_unmapped.is_some() {
            self.synchronize_application_frame_output(surface);
        }
        if self
            .idle_inhibiting_surfaces
            .iter()
            .any(|inhibitor| root_surface(&inhibitor.surface) == root_surface(surface))
        {
            self.idle_inhibitors_changed = true;
        }
        // Re-announces keyboard focus when a window becomes showable: unlike Wayland clients,
        // Xwayland applies focus immediately on enter and cannot focus an unmapped window.
        if let Some(mapped) = newly_mapped {
            info!(
                event = "window_became_showable",
                window = mapped,
                focused = self.focused_window,
                announced = self.keyboard_focus_target().is_some()
            );
            self.restate_keyboard_focus();
            // After the announcement a showable window can act on, so typing
            // kept for it follows the enter that says where it is going.
            self.deliver_keyboard_hold(self.focused_window);
        }
        // Placed inlays damage only their box without changing layout; unplaced inlays request no
        // redraw so clients animating offscreen cost nothing.
        if is_inlay {
            if let Some(placement) = self.inlay_of(surface).and_then(InlayRecord::presented) {
                self.redraw_requested.region(placement);
                // A client that draws into a box the pointer is already
                // resting in has changed what a click there reaches.
                self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
            }
            return;
        }
        // Re-syncs pointer focus on window map/unmap, popup, or X11 override-redirect commits
        // because layout/input-region changes under a stationary pointer alter click targets.
        if newly_mapped.is_some()
            || newly_unmapped.is_some()
            || self.popups.find_popup(&root_surface(surface)).is_some()
            || self.override_redirect_owner(surface).is_some()
        {
            self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        }
        // A window the desktop is withholding is on no output, so its client's
        // own repaints — a blinking caret, an animation — compose nothing new
        // until the desktop shows it again, which redraws everything anyway.
        let root = root_surface(surface);
        let withheld = self.windows.iter().any(|window| {
            !window.presentation.shown
                && !self.window_is_controlled(window.id)
                && window.draws(&root)
        });
        if !withheld {
            // Damage only the window's commit region so multi-display setups don't redraw every
            // output at client frame rate; unassociated surfaces fall back to `everything()`.
            match self.commit_damage(&root) {
                Some(damage) => self.redraw_requested.region(damage),
                None => self.redraw_requested.everything(),
            }
        }
    }
}

impl IdleInhibitHandler for WaylandState {
    fn inhibit(&mut self, surface: WlSurface) {
        if let Some(inhibitor) = self
            .idle_inhibiting_surfaces
            .iter_mut()
            .find(|inhibitor| inhibitor.surface == surface)
        {
            let old_count = inhibitor.count;
            inhibitor.count = inhibitor.count.saturating_add(1);
            self.idle_inhibitors_changed |= old_count < MAX_IDLE_INHIBITORS_PER_APPLICATION;
            return;
        }

        let application = surface.client().and_then(|client| {
            client
                .get_data::<ClientState>()
                .and_then(|state| state.application.clone())
        });
        let launch_surfaces = self
            .idle_inhibiting_surfaces
            .iter()
            .filter(|inhibitor| inhibitor.application == application)
            .count();
        if launch_surfaces
            >= usize::try_from(MAX_IDLE_INHIBITORS_PER_APPLICATION).unwrap_or(usize::MAX)
        {
            // Smithay has already made the protocol object by the time this
            // handler runs. Leave an excess surface uninhibiting rather than
            // letting one connection consume another launch's bounded state.
            return;
        }
        let global_limit = MAX_IDLE_INHIBITOR_APPLICATIONS.saturating_mul(
            usize::try_from(MAX_IDLE_INHIBITORS_PER_APPLICATION).unwrap_or(usize::MAX),
        );
        if self.idle_inhibiting_surfaces.len() >= global_limit {
            // Reaching this requires every possible application identity to
            // consume its own allowance; it is still a hard broker memory
            // bound, and never lets one launch take another launch's quota.
            return;
        }
        self.idle_inhibiting_surfaces.push(NativeIdleInhibitor {
            surface,
            count: 1,
            application,
        });
        self.idle_inhibitors_changed = true;
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(index) = self
            .idle_inhibiting_surfaces
            .iter()
            .position(|inhibitor| inhibitor.surface == surface)
        {
            let old_count = self.idle_inhibiting_surfaces[index].count;
            if old_count > 1 {
                self.idle_inhibiting_surfaces[index].count -= 1;
                self.idle_inhibitors_changed |= old_count <= MAX_IDLE_INHIBITORS_PER_APPLICATION;
            } else {
                self.idle_inhibiting_surfaces.swap_remove(index);
                self.idle_inhibitors_changed = true;
            }
        }
    }
}

impl BufferHandler for WaylandState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for WaylandState {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }

    fn admit_kept_descriptor(&mut self, client: &Client) -> Option<KeptObjectCharge> {
        self.admit_kept_object(client, KeptDescriptor::ShmPool)
    }
}

impl DmabufHandler for WaylandState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    /// Queues the DMA-BUF import for `Runtime` (which owns the DRM renderer); `notifier` outlives
    /// this call and is answered before dispatch returns so clients don't lose a frame.
    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        #[cfg(test)]
        if let Some(observed) = self.seat.user_data().get::<std::sync::Mutex<Vec<Dmabuf>>>() {
            observed.lock().unwrap().push(dmabuf.clone());
        }
        self.pending_dmabuf_imports.push((dmabuf, notifier));
    }

    fn admit_kept_descriptor(&mut self, client: &Client) -> Option<KeptObjectCharge> {
        self.admit_kept_object(client, KeptDescriptor::DmabufPlane)
    }
}

impl DrmSyncobjHandler for WaylandState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.explicit_sync.as_mut()
    }

    fn admit_kept_descriptor(&mut self, client: &Client) -> Option<KeptObjectCharge> {
        self.admit_kept_object(client, KeptDescriptor::SyncTimeline)
    }
}

impl OutputHandler for WaylandState {
    fn output_bound(
        &mut self,
        output: Output,
        resource: smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
    ) {
        self.source_colors.bound(output, resource);
    }
}

impl FractionalScaleHandler for WaylandState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // Sets initial preferred scale from `surface_output_index` before drawing or role
        // assignment so the first buffer has the right resolution; later placement, subsurface
        // attachment, or `new_popup` re-announces it.
        let scale = self.display_render_scale(self.surface_output_index(&surface));
        compositor::with_states(&surface, |states| {
            fractional_scale::with_fractional_scale(states, |fractional| {
                fractional.set_preferred_scale(scale);
            });
        });
    }
}

impl PointerConstraintsHandler for WaylandState {
    /// Defers constraint evaluation to the loop thread (`pointer_constraints_asked = true`) rather
    /// than protocol dispatch, because policy, focus, and screen placement may not be settled yet.
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        self.pointer_constraints_asked = true;
    }

    /// Intentional no-op: Smithay already stores the hint on the constraint for pointer-release
    /// warp, and while locked the desktop cursor isn't drawn from it.
    fn cursor_position_hint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        _location: SmithayPoint<f64, Logical>,
    ) {
    }
}

impl SeatHandler for WaylandState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = input_delivery::PointerFocusTarget;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn pointer_bound(
        &mut self,
        seat: &Seat<Self>,
        pointer: &smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer,
    ) {
        self.initialize_physical_pointer(seat, pointer);
    }

    fn led_state_changed(&mut self, seat: &Seat<Self>, led_state: LedState) {
        // Window-control seats have independent keymaps and modifiers. Only
        // the physical seat may change the person's hardware indicators.
        if seat != &self.seat {
            return;
        }
        // The seat's own account of its lock indicators. A keyboard whose
        // lights disagree with this line was changed by something other than
        // the seat, which is what tells a lost key apart from a lost light.
        info!(
            event = "keyboard_leds_changed",
            caps = led_state.caps.unwrap_or(false),
            num = led_state.num.unwrap_or(false),
            scroll = led_state.scroll.unwrap_or(false)
        );
        if let Some(sender) = &self.keyboard_led_sender {
            if let Err(error) = sender.update(led_state) {
                error!(event = "keyboard_led_update_failed", %error);
            }
        }
    }

    fn virtual_keyboard_input(
        &mut self,
        seat: &Seat<Self>,
        client: &Client,
        key: Option<(u32, bool, Option<char>)>,
        modifiers: ModifiersState,
    ) -> bool {
        if seat != &self.seat {
            return false;
        }
        if self.desktop_appearance.lock_screen
            || self.input_method.suspended
            || !self.input_method.authority.admits(client)
            || self.seat.input_method().client().as_ref() != Some(client)
        {
            return true;
        }
        let Some(context) = &self.input_method.local else {
            return false;
        };
        if let Some((evdev_code, pressed, text)) = key {
            self.pending_client_events.push_from(
                Some(client.id()),
                DesktopEvent::TextInputKey {
                    after_transaction: self
                        .input_method
                        .pending_transaction
                        .filter(|(_, target)| *target == context.context.target)
                        .map(|(sequence, _)| sequence),
                    target: context.context.target,
                    key: KeyPress {
                        press_serial: 0,
                        physical_modifiers: None,
                        evdev_code,
                        // This callback supplies the engine's key/text, not an
                        // accepted seat keysym for manual local Compose.
                        keysym: 0,
                        state: if pressed {
                            ShortcutKeyState::Pressed
                        } else {
                            ShortcutKeyState::Released
                        },
                        modifiers: ShortcutModifiers {
                            ctrl: modifiers.ctrl,
                            alt: modifiers.alt,
                            logo: modifiers.logo,
                            shift: modifiers.shift,
                        },
                        other_modifiers: modifiers.iso_level3_shift || modifiers.iso_level5_shift,
                        broker_owned: false,
                        remote: true,
                        text: text.filter(|c| !c.is_control()),
                    },
                },
            );
        }
        true
    }

    fn virtual_keyboard_key_delivered(
        &mut self,
        seat: &Seat<Self>,
        surface: Option<&WlSurface>,
        serial: Serial,
        pressed: bool,
    ) {
        // A key an input method hands back, or another virtual keyboard
        // types, reaches the focused client past the seat's keyboard grabs,
        // and may open that client's menu like a key typed on the keyboard.
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        note_seat_press(seat, key_press_source(state), serial, surface);
    }

    fn touch_down_delivered(
        &mut self,
        seat: &Seat<Self>,
        surface: Option<&WlSurface>,
        serial: Serial,
    ) {
        // While a finger is down every later one goes to the surface the
        // first touched, whatever lies under it, so this is where a touch is
        // known to have reached a client, and so the touch its menus may name.
        note_seat_press(seat, PressSource::Touch, serial, surface);
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocusTarget>) {
        // Updates `clipboard_focus` and data-device focus with keyboard focus, since Wayland only
        // delivers clipboard selections to the currently keyboard-focused client.
        let client = focused
            .map(KeyboardFocusTarget::surface)
            .and_then(|surface| self.display_handle.get_client(surface.id()).ok());
        if seat != &self.seat {
            set_data_device_focus(&self.display_handle, seat, client);
            return;
        }
        self.retire_target_geometry_observer();
        self.clipboard_focus = client.as_ref().map(Client::id);
        set_data_device_focus(&self.display_handle, seat, client);
        // The input method follows the keyboard, including back to a window
        // whose client was never told it had lost it.
        self.follow_keyboard_with_text_input(focused.map(KeyboardFocusTarget::surface));
        info!(
            event = "keyboard_focus_changed",
            focused = focused.is_some()
        );
    }

    /// Handles client cursor updates (Smithay already verified pointer ownership/serial and resets
    /// on leave); retains any custom `WlSurface` locally and exposes only an opaque generic source
    /// to the generation so pixels and app identity stay private.
    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        if seat != &self.seat {
            return;
        }
        self.retained_input.current_cursor = Some(image.clone());
        if self.tablet_cursor_tool.is_none() {
            self.apply_client_cursor(image);
        }
    }
}

/// Maps standard `CursorIcon`s to `PointerCursor`; newer/unknown variants fall back to `Default`
/// rather than guessing.
pub(super) fn pointer_cursor_for(icon: CursorIcon) -> PointerCursor {
    match icon {
        CursorIcon::Default => PointerCursor::Default,
        CursorIcon::ContextMenu => PointerCursor::ContextMenu,
        CursorIcon::Help => PointerCursor::Help,
        CursorIcon::Pointer => PointerCursor::Pointer,
        CursorIcon::Progress => PointerCursor::Progress,
        CursorIcon::Wait => PointerCursor::Wait,
        CursorIcon::Cell => PointerCursor::Cell,
        CursorIcon::Crosshair => PointerCursor::Crosshair,
        CursorIcon::Text => PointerCursor::Text,
        CursorIcon::VerticalText => PointerCursor::VerticalText,
        CursorIcon::Alias => PointerCursor::Alias,
        CursorIcon::Copy => PointerCursor::Copy,
        CursorIcon::Move => PointerCursor::Move,
        CursorIcon::NoDrop => PointerCursor::NoDrop,
        CursorIcon::NotAllowed => PointerCursor::NotAllowed,
        CursorIcon::Grab => PointerCursor::Grab,
        CursorIcon::Grabbing => PointerCursor::Grabbing,
        CursorIcon::EResize => PointerCursor::EResize,
        CursorIcon::NResize => PointerCursor::NResize,
        CursorIcon::NeResize => PointerCursor::NeResize,
        CursorIcon::NwResize => PointerCursor::NwResize,
        CursorIcon::SResize => PointerCursor::SResize,
        CursorIcon::SeResize => PointerCursor::SeResize,
        CursorIcon::SwResize => PointerCursor::SwResize,
        CursorIcon::WResize => PointerCursor::WResize,
        CursorIcon::EwResize => PointerCursor::EwResize,
        CursorIcon::NsResize => PointerCursor::NsResize,
        CursorIcon::NeswResize => PointerCursor::NeswResize,
        CursorIcon::NwseResize => PointerCursor::NwseResize,
        CursorIcon::ColResize => PointerCursor::ColResize,
        CursorIcon::RowResize => PointerCursor::RowResize,
        CursorIcon::AllScroll => PointerCursor::AllScroll,
        CursorIcon::ZoomIn => PointerCursor::ZoomIn,
        CursorIcon::ZoomOut => PointerCursor::ZoomOut,
        CursorIcon::DndAsk => PointerCursor::DndAsk,
        CursorIcon::AllResize => PointerCursor::AllResize,
        _ => PointerCursor::Default,
    }
}

/// Per-launch cap on live windows and menus (including X11), bounding O(N) surface walks on
/// creation/destruction well above normal app needs.
pub(super) const MAX_LAUNCH_SHELL_SURFACES: usize = 1024;

impl WaylandState {
    pub(super) fn launch_shell_surfaces(&self, account: &Arc<LaunchDescriptorAccount>) -> usize {
        let belongs = |client: Option<Client>| {
            client.is_some_and(|client| {
                Arc::ptr_eq(&self.descriptor_accounts.of_client(&client), account)
            })
        };
        let x_servers = self
            .xwayland
            .iter()
            .filter(|instance| belongs(Some(instance.client.clone())))
            .collect::<Vec<_>>();
        let windows = self
            .windows
            .iter()
            .filter(|window| window.shell.alive())
            .filter(|window| match &window.shell {
                WindowShell::Xdg(toplevel) => belongs(toplevel.wl_surface().client()),
                WindowShell::X11(surface) => surface.xwm_id().is_some_and(|xwm| {
                    x_servers
                        .iter()
                        .any(|instance| instance.xwm.as_ref().is_some_and(|wm| wm.id() == xwm))
                }),
            })
            .count();
        let menus = self
            .xdg_shell
            .popup_surfaces()
            .iter()
            .filter(|popup| popup.alive() && belongs(popup.wl_surface().client()))
            .count();
        let x_menus = x_servers
            .iter()
            .map(|instance| instance.override_redirect.len())
            .sum::<usize>();
        windows + menus + x_menus
    }

    /// Checks per-launch surface quota; warns once until well below the cap (subsequent refusals
    /// and `warn_once = false` menu refusals log at `debug` only to prevent journal flooding).
    pub(super) fn admit_shell_surface(
        &self,
        account: &Arc<LaunchDescriptorAccount>,
        event: &'static str,
        warn_once: bool,
    ) -> bool {
        let held = self.launch_shell_surfaces(account);
        if held < MAX_LAUNCH_SHELL_SURFACES {
            if held <= MAX_LAUNCH_SHELL_SURFACES / 2 {
                account.shell_surfaces_well_below_limit();
            }
            return true;
        }
        let application_id = account.application_id();
        if warn_once && account.first_shell_surface_refusal() {
            warn!(
                event,
                application_id = ?application_id,
                limit = MAX_LAUNCH_SHELL_SURFACES,
                "an application has too many windows and menus open; its next ones are refused"
            );
        } else {
            debug!(
                event,
                application_id = ?application_id,
                limit = MAX_LAUNCH_SHELL_SURFACES,
                "refused a window or menu over the application's limit"
            );
        }
        false
    }
}

impl XdgShellHandler for WaylandState {
    fn client_pong(&mut self, client: smithay::wayland::shell::xdg::ShellClient) {
        self.window_probe_pong(client);
    }

    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let client = self
            .display_handle
            .get_client(surface.wl_surface().id())
            .ok();
        // Refused before anything is taken for it: the launch's queued
        // placement and its X server's are the next window's.
        if let Some(client) = &client {
            let account = self.descriptor_accounts.of_client(client);
            if !self.admit_shell_surface(&account, "wayland_window_over_launch_limit", true) {
                let display = self.display_handle.clone();
                wayland_client::post_display_no_memory(
                    &display,
                    &client.id(),
                    "this application has too many windows and menus open",
                );
                return;
            }
        }
        let application = client.and_then(|client| {
            client
                .get_data::<ClientState>()
                .and_then(|state| state.application.clone())
        });
        let placement = self.take_application_placement(application.as_ref());
        // For `LaunchSize::Program`, configure without a size (`ClientSize::AWAITED`) per xdg-shell
        // so the client picks its initial size via its first buffer before the compositor imposes
        // any size.
        let client_size = match placement.size {
            LaunchSize::Desktop => ClientSize::STATED,
            LaunchSize::Program => ClientSize::AWAITED,
        };
        let application_id = placement.application.clone();
        let application_instance = application.as_ref().map(|identity| identity.instance);
        let window_id = self.adopt_window(
            WindowShell::Xdg(surface),
            placement.rectangle,
            placement.application,
            WindowOrigin {
                application_instance,
                launch_context: placement.launch_context,
                arrival: placement.arrival,
                desktop_initiated: placement.desktop_initiated,
            },
            client_size,
        );
        info!(
            event = "application_configured",
            window = window_id,
            application_id = ?application_id
        );
    }

    fn admit_popup(&mut self, client: &Client) -> bool {
        let account = self.descriptor_accounts.of_client(client);
        self.admit_shell_surface(&account, "xdg_popup_over_launch_limit", false)
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.constrain_popup(&surface);
        let root = self.popup_root_window(&surface);
        let application_id = root
            .and_then(|window| window.application.as_deref())
            .unwrap_or("unmanaged")
            .to_owned();
        let scale = root
            .map(|window| window.rectangle)
            .map_or(1.0, |rectangle| self.window_render_scale(rectangle));
        // Tracked before it is configured, so the sweep below can find it.
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
            error!(event = "popup_track_failed", %error);
            return;
        }
        // Must sync scales after `track_popup` and before `send_configure`: popups sit outside
        // window trees and only receive output/fractional scale here before drawing their first
        // buffer, avoiding scale-1 magnification and toolkit coordinate mismatches.
        self.synchronize_surface_scales();
        if let Err(error) = surface.send_configure() {
            error!(event = "popup_configure_failed", %error);
            return;
        }
        self.redraw_requested.everything();
        info!(event = "popup_created", application_id = %application_id, scale);
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // Implements the xdg-shell popup-grab contract: keyboard follows the topmost popup, and an
        // outside press dismisses the popup chain instead of passing through.
        let Some(seat) = self.input_seat(&seat) else {
            return;
        };
        // A popup the desktop never took in, such as one nested beyond the
        // popup depth limit and dismissed as it was made, never takes a seat.
        if self.popups.find_popup(surface.wl_surface()).is_none() {
            return;
        }
        let authorized = popup_grab_authorized(&self.popups, &seat, &surface, serial);
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        if !self.seat_may_control_surface(&seat, &root) {
            return;
        }
        let Some(root_window) = self
            .windows
            .iter()
            .find(|window| window.shell.alive() && window.draws(&root))
            .map(|window| window.id)
        else {
            return;
        };
        // Only in answer to the person: a menu the client's own latest press
        // opened, or one nested in the grab it already holds. Anything else
        // is dismissed, and the keyboard stays where it was.
        if !authorized {
            debug!(event = "popup_grab_refused", window = root_window);
            let _ = PopupManager::dismiss_popup(&root, &popup);
            // A menu that already held the seat, or held it beneath the
            // refused one, does not go on holding it once dismissed.
            self.retire_dismissed_popup_grab(&seat);
            return;
        }
        let Ok(mut grab) = self.popups.grab_popup(root.into(), popup, &seat, serial) else {
            return;
        };
        let Some(keyboard) = seat.get_keyboard() else {
            return;
        };
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        let nested = grab.previous_serial().unwrap_or_else(|| grab.serial());
        // A seat some other grab already owns is never taken over; only the
        // grab this popup nests inside may hand it on.
        if (keyboard.is_grabbed() && !keyboard.has_grab(serial) && !keyboard.has_grab(nested))
            || (pointer.is_grabbed() && !pointer.has_grab(serial) && !pointer.has_grab(nested))
        {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        let focus = grab.current_grab();
        if seat == self.seat && keyboard.current_focus() != focus {
            self.stop_keyboard_delivery(false, false);
        }
        // Replacing the parent pointer grab retires its matching keyboard
        // grab too. Do that before installing the nested keyboard grab,
        // which may legitimately reuse the parent's input serial.
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        keyboard.set_focus(self, focus, serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        keep_seat_popup_grab(&seat, &grab);
        if seat == self.seat {
            self.physical_popup_grab = Some((root_window, grab));
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        // Honor only a move that the live implicit pointer grab authorizes:
        // the client must name that grab's serial, and the grab must have
        // started on a surface belonging to the toplevel it wants to move.
        if !self.pointer.has_grab(serial) {
            return;
        }
        let Some(start_data) = self.pointer.grab_start_data() else {
            return;
        };
        let Some((grab_surface, _)) = start_data.focus else {
            return;
        };
        let grab_surface = root_surface(&grab_surface);
        if &grab_surface != surface.wl_surface() {
            return;
        }
        let Some(window) = self.windows.iter().find(|window| {
            window.shell.alive() && window.mapped && window.draws(surface.wl_surface())
        }) else {
            return;
        };
        let window = window.id;
        // The single pointer holds at most one grab, so requests arriving in
        // one dispatch cycle collapse to the newest one.
        self.pending_move_request = Some(PendingMoveRequest {
            drag_id: None,
            window,
            button: start_data.button,
            move_origin: self
                .held_pointer_presses
                .native_origin(start_data.button, serial),
            grab_offset: None,
        });
        self.take_over_the_move_press(window);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.record_window_state_request(&surface, WindowStateRequest::Maximize);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.record_window_state_request(&surface, WindowStateRequest::Unmaximize);
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<wl_output::WlOutput>,
    ) {
        // Intentionally ignores client-requested `_output`: window output placement is owned by the
        // desktop, and fullscreen applies to the window's current display.
        self.record_window_state_request(&surface, WindowStateRequest::Fullscreen);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.record_window_state_request(&surface, WindowStateRequest::Unfullscreen);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.record_window_state_request(&surface, WindowStateRequest::Minimize);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.constrain_popup(&surface);
        surface.send_repositioned(token);
        self.redraw_requested.everything();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.forget_window(&WindowShell::Xdg(surface));
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.popups.cleanup();
        info!(event = "popup_dismissed");
        // A dismissed menu hands the seat back: re-apply the focus the
        // generation last chose, which the popup's keyboard grab held off
        // while it was open, and re-resolve what the pointer now sits on.
        let focused_window = self.focused_window;
        self.synchronize_window_focus(focused_window);
        self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        self.redraw_requested.everything();
    }
}

/// Tests held-commit waits with an ordinary `eventfd` because importing a real DRM timeline
/// requires a DRM device (headless uses a placeholder in `headless/dmabuf.rs`).
#[cfg(test)]
mod held_commit_tests {
    use super::*;

    #[test]
    fn a_held_commits_wait_ends_with_its_surface_and_closes_its_eventfd() {
        // SAFETY: eventfd returns one new descriptor, owned here.
        let wake: Arc<OwnedFd> = Arc::new(unsafe {
            let wake = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            assert!(wake >= 0, "{}", io::Error::last_os_error());
            std::os::fd::FromRawFd::from_raw_fd(wake)
        });
        let held = HeldAcquires::default();
        held.keep(&wake);
        let (blocker, source, mut release) = acquire_wait(&wake);
        let mut event_loop = EventLoop::<usize>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(source, move |_, _, fired| {
                *fired += 1;
                release()
            })
            .unwrap();
        let wake = {
            let weak = Arc::downgrade(&wake);
            drop(wake);
            weak
        };

        let mut fired = 0;
        event_loop
            .dispatch(Some(Duration::ZERO), &mut fired)
            .unwrap();
        assert_eq!(fired, 0);
        assert_eq!(blocker.state(), BlockerState::Pending);
        assert!(wake.upgrade().is_some());

        // What the surface's destruction does.
        held.wake_all();
        event_loop
            .dispatch(Some(Duration::ZERO), &mut fired)
            .unwrap();
        assert_eq!(fired, 1);
        assert_eq!(blocker.state(), BlockerState::Released);
        assert!(wake.upgrade().is_none(), "the eventfd was left open");
        held.wake_all();
        event_loop
            .dispatch(Some(Duration::ZERO), &mut fired)
            .unwrap();
        assert_eq!(fired, 1);
    }
}
