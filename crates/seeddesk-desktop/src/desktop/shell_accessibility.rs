//! Screen reader controls mirror shell_ui_inventory_within plus reader-only focus, selection,
//! password role, and notification text (omitted from agent diagnostics).
//! Synthesized presses restore the pointer, and are refused while a protective curtain (lock,
//! PolicyKit, consent) owns input since any bus client can request them.

use super::*;
use seeddesk_ui::accessibility::{Action, Target, WindowSnapshot};

/// The most controls the reader path collects from the whole shell; one
/// surface is further bounded by the engine's own per-window limit.
pub(super) const READER_NODES: usize = 512;
/// Pointer movement alone describes the shell again at most this often. Keys,
/// presses and every other event describe it at once; the clock's tick each
/// second catches up whatever movement left behind.
const MOTION_REDESCRIBE: Duration = Duration::from_millis(100);
const LEFT_BUTTON: u32 = 0x110;

thread_local! {
    /// What was last described and when: the composition it was read from.
    static DESCRIBED: Cell<Option<(u64, Instant)>> = const { Cell::new(None) };
    static PENDING_CONTEXT: RefCell<Option<WidgetInventoryNode>> = const { RefCell::new(None) };
}

/// Whether a request is input a screen reader follows at once.
pub(super) fn is_reader_input(request: &BrokerRequest) -> bool {
    matches!(
        request,
        BrokerRequest::Key { .. }
            | BrokerRequest::Event {
                event: DesktopEvent::PointerButton { .. },
                ..
            }
    )
}

/// Answer one broker request, carrying out what a screen reader asked for
/// when the request is the nudge that says something is waiting.
pub(super) fn answer_with_reader(
    request: BrokerRequest,
    policy: &DesktopPolicy,
) -> DesktopResponse {
    let publication = CompositionPublication::defer(&request);
    note_dwell_request(&request);
    let turn = is_reader_turn(&request);
    if matches!(
        request,
        BrokerRequest::Key { .. } | BrokerRequest::Event { .. }
    ) {
        // Only an activated generation is sent these.
        crate::screen_reader::start();
    }
    // Retain caller's KeyInputSource namespace across delayed ring activation after key adapter
    // returns.
    let source = match &request {
        BrokerRequest::Key {
            source: KeyInputSource::Remote { input },
            ..
        }
        | BrokerRequest::Event {
            event: DesktopEvent::RemoteInput { input, .. },
            ..
        } => ShortcutInputSource::Remote(*input),
        BrokerRequest::Key {
            source: KeyInputSource::Virtual { source, .. },
            ..
        }
        | BrokerRequest::Event {
            event:
                DesktopEvent::InputRouting {
                    input:
                        seeddesk_core::desktop_protocol::InputRoutingEvent::VirtualKey {
                            source, ..
                        },
                },
            ..
        } => ShortcutInputSource::Virtual(*source),
        _ => current_key_source(),
    };
    let response = with_key_source(source, || {
        finish_mouse_keys(finish_slow_key(finish_context_press(
            finish_ring_press(handle_request(request, policy), policy),
            policy,
        )))
    });
    let response = if turn {
        carry_out(response, policy)
    } else {
        response
    };
    publication.finish(finish_dwell(response, policy))
}

fn reader_state_identity(state: &DesktopState) -> u64 {
    let scene = if state.scene_id != 0 && state.scene.is_empty() && state.scene_rasters.is_empty() {
        state.scene_id
    } else {
        composition_identity(&state.scene, &state.scene_rasters)
    };
    let background = if state.background_id != 0
        && state.background.is_empty()
        && state.background_rasters.is_empty()
    {
        state.background_id
    } else {
        composition_identity(&state.background, &state.background_rasters)
    };
    scene ^ background.rotate_left(1) ^ notification_arrival_revision().rotate_left(2)
}

#[cfg(test)]
pub(super) fn reset_reader_described() {
    DESCRIBED.with(|described| described.set(None));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderDue {
    NotDue,
    Fresh,
    Update,
}

/// Returns whether a description is due (immediately on key/press, or after MOTION_REDESCRIBE) and
/// records it as given when true.
fn reader_description_due(
    state: &DesktopState,
    input: bool,
    wanted: bool,
    now: Instant,
) -> ReaderDue {
    if !wanted {
        DESCRIBED.with(|described| described.set(None));
        forget_notification_arrivals();
        return ReaderDue::NotDue;
    }
    let identity = reader_state_identity(state);
    let due = DESCRIBED.with(|described| match described.get() {
        None => ReaderDue::Fresh,
        Some((last, at)) => {
            if last != identity && (input || now.duration_since(at) >= MOTION_REDESCRIBE) {
                ReaderDue::Update
            } else {
                ReaderDue::NotDue
            }
        }
    });
    if due != ReaderDue::NotDue {
        DESCRIBED.with(|described| described.set(Some((identity, now))));
    }
    due
}

/// Compares every structural field of `ProtocolDesktopState` that shell
/// inventory or reader descriptions can observe, ignoring per-request
/// bookkeeping (`revision`, `activity`, `wake_after_micros`), cursor visuals,
/// and scene/background output payloads. Exhaustive destructuring ensures new
/// protocol fields are never silently ignored.
fn idle_protocol_matches(a: &ProtocolDesktopState, b: &ProtocolDesktopState) -> bool {
    let ProtocolDesktopState {
        schema: a_schema,
        revision: _,
        repository_catalog_id: a_repo,
        pointer: a_pointer,
        pointer_cursor: _,
        active_drag: a_drag,
        activity: _,
        keyboard: a_keyboard,
        input_routing: a_routing,
        power: a_power,
        idle_inhibitors: a_inhibitors,
        outputs: a_outputs,
        displays: a_displays,
        disabled_displays: a_disabled_displays,
        display_change: a_display_change,
        windows: a_windows,
        remote_input: a_remote_input,
        inlays: a_inlays,
        layer_surfaces: a_layer_surfaces,
        focused_layer_surface: a_focused_layer_surface,
        desktop_tools: a_desktop_tools,
        open_path_links: a_open_path_links,
        captures: a_captures,
        clipboard_history: a_clipboard_history,
        service_sockets: a_service_sockets,
        application_session_control: a_app_session_control,
        focused_window: a_focused_window,
        target_geometry: a_target_geometry,
        theme_access: a_theme_access,
        keyboard_hold: a_keyboard_hold,
        claimed_pointer_buttons: a_claimed_pointer_buttons,
        claimed_swipe_fingers: a_claimed_swipe_fingers,
        pointer_hold: a_pointer_hold,
        pointer_borrowed: a_pointer_borrowed,
        input_access: a_input_access,
        keyboard_delivery: a_keyboard_delivery,
        keyboard_delivery_state: a_keyboard_delivery_state,
        appearance: a_appearance,
        scene: _,
        scene_rasters: _,
        scene_id: _,
        scene_splice: _,
        scene_raster_splice: _,
        capture_scene: _,
        capture_scene_rasters: _,
        capture_scene_id: _,
        capture_scene_splice: _,
        capture_scene_raster_splice: _,
        capture_scene_plane: _,
        background: _,
        background_rasters: _,
        background_id: _,
        background_splice: _,
        background_raster_splice: _,
        generation_state: _,
        persistent_state: _,
        prepared_executables: a_prepared_executables,
        background_work_unavailable: a_background_work_unavailable,
        wake_after_micros: _,
    } = a;
    let ProtocolDesktopState {
        schema: b_schema,
        revision: _,
        repository_catalog_id: b_repo,
        pointer: b_pointer,
        pointer_cursor: _,
        active_drag: b_drag,
        activity: _,
        keyboard: b_keyboard,
        input_routing: b_routing,
        power: b_power,
        idle_inhibitors: b_inhibitors,
        outputs: b_outputs,
        displays: b_displays,
        disabled_displays: b_disabled_displays,
        display_change: b_display_change,
        windows: b_windows,
        remote_input: b_remote_input,
        inlays: b_inlays,
        layer_surfaces: b_layer_surfaces,
        focused_layer_surface: b_focused_layer_surface,
        desktop_tools: b_desktop_tools,
        open_path_links: b_open_path_links,
        captures: b_captures,
        clipboard_history: b_clipboard_history,
        service_sockets: b_service_sockets,
        application_session_control: b_app_session_control,
        focused_window: b_focused_window,
        target_geometry: b_target_geometry,
        theme_access: b_theme_access,
        keyboard_hold: b_keyboard_hold,
        claimed_pointer_buttons: b_claimed_pointer_buttons,
        claimed_swipe_fingers: b_claimed_swipe_fingers,
        pointer_hold: b_pointer_hold,
        pointer_borrowed: b_pointer_borrowed,
        input_access: b_input_access,
        keyboard_delivery: b_keyboard_delivery,
        keyboard_delivery_state: b_keyboard_delivery_state,
        appearance: b_appearance,
        scene: _,
        scene_rasters: _,
        scene_id: _,
        scene_splice: _,
        scene_raster_splice: _,
        capture_scene: _,
        capture_scene_rasters: _,
        capture_scene_id: _,
        capture_scene_splice: _,
        capture_scene_raster_splice: _,
        capture_scene_plane: _,
        background: _,
        background_rasters: _,
        background_id: _,
        background_splice: _,
        background_raster_splice: _,
        generation_state: _,
        persistent_state: _,
        prepared_executables: b_prepared_executables,
        background_work_unavailable: b_background_work_unavailable,
        wake_after_micros: _,
    } = b;
    a_schema == b_schema
        && a_repo == b_repo
        && a_pointer.x.to_bits() == b_pointer.x.to_bits()
        && a_pointer.y.to_bits() == b_pointer.y.to_bits()
        && a_drag == b_drag
        && super::private_state::keyboard_matches_ignoring_timestamp(a_keyboard, b_keyboard)
        && a_routing == b_routing
        && a_power == b_power
        && a_inhibitors == b_inhibitors
        && a_outputs == b_outputs
        && a_displays == b_displays
        && a_disabled_displays == b_disabled_displays
        && a_display_change == b_display_change
        && a_windows == b_windows
        && a_remote_input == b_remote_input
        && a_inlays == b_inlays
        && a_layer_surfaces == b_layer_surfaces
        && a_focused_layer_surface == b_focused_layer_surface
        && a_desktop_tools == b_desktop_tools
        && a_open_path_links == b_open_path_links
        && a_captures == b_captures
        && a_clipboard_history == b_clipboard_history
        && a_service_sockets == b_service_sockets
        && a_app_session_control == b_app_session_control
        && a_focused_window == b_focused_window
        && a_target_geometry == b_target_geometry
        && a_theme_access == b_theme_access
        && a_keyboard_hold == b_keyboard_hold
        && a_claimed_pointer_buttons == b_claimed_pointer_buttons
        && a_claimed_swipe_fingers == b_claimed_swipe_fingers
        && a_pointer_hold == b_pointer_hold
        && a_pointer_borrowed == b_pointer_borrowed
        && a_input_access == b_input_access
        && a_keyboard_delivery == b_keyboard_delivery
        && a_keyboard_delivery_state == b_keyboard_delivery_state
        && a_appearance.scene_plane == b_appearance.scene_plane
        && a_appearance.lock_screen == b_appearance.lock_screen
        && a_appearance.credential_prompt == b_appearance.credential_prompt
        && a_appearance.held_desktop_frame == b_appearance.held_desktop_frame
        && a_appearance.zoom_percent == b_appearance.zoom_percent
        && a_appearance.zoom_anchor == b_appearance.zoom_anchor
        && a_appearance.observe_target_geometry == b_appearance.observe_target_geometry
        && a_prepared_executables == b_prepared_executables
        && a_background_work_unavailable == b_background_work_unavailable
}

/// Snapshot of every non-clock, non-FPS input that `ShellInventoryCollection`
/// and `reader_windows_from` can observe on an idle desktop.
#[derive(Clone)]
struct IdleReaderKey {
    migration_protocol_rev: u64,
    protocol: ProtocolDesktopState,
    pointer: (u64, u64),
    generation_semantic_version: u64,
    persistent_version: u64,
    status_readings: StatusReadings,
    keyboard_tray: (bool, bool),
    warnings: Arc<Vec<Warning>>,
    tray: Rc<Vec<PublishedIcon>>,
    desktop_dir: Option<DesktopDirectorySnapshot>,
    locale: seeddesk_locale::Preferences,
    appearance_snapshot: seeddesk_ui::appearance::Snapshot,
    theme: Arc<seeddesk_ui::appearance::theme::Theme>,
    theme_fonts_active: Option<String>,
    theme_fonts_serial: i32,
    notification_arrival_rev: u64,
}

impl IdleReaderKey {
    fn capture(state: &DesktopState) -> Self {
        let theme_fonts_active = crate::appearance::theme_fonts::active();
        let theme_fonts_serial =
            crate::appearance::theme_fonts::serial(theme_fonts_active.as_deref());
        Self {
            migration_protocol_rev: state.migration_protocol_revision(),
            protocol: state.public().for_generation(),
            pointer: (state.pointer.x.to_bits(), state.pointer.y.to_bits()),
            generation_semantic_version: state.generation_state.semantic_version(),
            persistent_version: state.persistent_state.version(),
            status_readings: status_readings(),
            keyboard_tray: keyboard_tray_state(),
            warnings: current_warnings_arc(),
            tray: current_tray_rc(),
            desktop_dir: desktop_directory_snapshot(),
            locale: locale_preferences(),
            appearance_snapshot: seeddesk_ui::appearance::current(),
            theme: seeddesk_ui::appearance::theme::current(),
            theme_fonts_active,
            theme_fonts_serial,
            notification_arrival_rev: notification_arrival_revision(),
        }
    }

    fn mismatch_reason(&self, state: &DesktopState) -> Option<&'static str> {
        if self.generation_semantic_version != state.generation_state.semantic_version() {
            return Some("key:generation_semantic_version");
        }
        if self.persistent_version != state.persistent_state.version() {
            return Some("key:persistent_version");
        }
        if self.pointer != (state.pointer.x.to_bits(), state.pointer.y.to_bits()) {
            return Some("key:pointer");
        }
        if self.notification_arrival_rev != notification_arrival_revision() {
            return Some("key:notification_arrival_rev");
        }
        if self.keyboard_tray != keyboard_tray_state() {
            return Some("key:keyboard_tray");
        }
        if !super::private_state::keyboard_matches_ignoring_timestamp(
            &self.protocol.keyboard,
            &state.keyboard,
        ) {
            return Some("key:keyboard");
        }
        if !Arc::ptr_eq(&self.warnings, &current_warnings_arc()) {
            return Some("key:warnings");
        }
        if !Rc::ptr_eq(&self.tray, &current_tray_rc()) {
            return Some("key:tray");
        }
        if !Arc::ptr_eq(&self.theme, &seeddesk_ui::appearance::theme::current()) {
            return Some("key:theme");
        }
        if self.desktop_dir != desktop_directory_snapshot() {
            return Some("key:desktop_dir");
        }
        if self.status_readings != status_readings() {
            return Some("key:status_readings");
        }
        if self.locale != locale_preferences() {
            return Some("key:locale");
        }
        if self.appearance_snapshot != seeddesk_ui::appearance::current() {
            return Some("key:appearance_snapshot");
        }
        if self.migration_protocol_rev != state.migration_protocol_revision() {
            // `migrate_state_in_place` (e.g. on caught-up `Wake` events) rewrites
            // `state.appearance` / windows in place even when nothing structural
            // changed. For stripped `for_generation()` runtime snapshots, verify
            // exact structural equality of every protocol field directly.
            let stripped = state.scene.is_empty()
                && state.scene_rasters.is_empty()
                && state.background.is_empty()
                && state.background_rasters.is_empty();
            if !stripped {
                return Some("key:migration_protocol_rev_unstripped");
            }
            if !idle_protocol_matches(&self.protocol, state.public()) {
                return Some("key:protocol");
            }
        }
        let theme_fonts_active = crate::appearance::theme_fonts::active();
        let theme_fonts_serial =
            crate::appearance::theme_fonts::serial(theme_fonts_active.as_deref());
        if self.theme_fonts_active != theme_fonts_active
            || self.theme_fonts_serial != theme_fonts_serial
        {
            return Some("key:theme_fonts");
        }
        None
    }
}

/// Returns `None` when `state` is a clean idle desktop whose shell geometry and
/// AT-SPI control set cannot change across idle clock/FPS ticks or visual-only
/// scene refreshes while [`IdleReaderKey`] matches.
pub(super) fn reader_idle_blocker(state: &DesktopState) -> Option<&'static str> {
    if state.generation_state.is_null() {
        return Some("generation_state_null");
    }
    if state.active_drag.is_some()
        || !state.open_path_links.is_empty()
        || state.appearance.lock_screen
        || state.appearance.credential_prompt
        || state.appearance.held_desktop_frame.is_some()
    {
        return Some("protocol_modal_or_drag");
    }
    if shown_text::holding()
        || shown_text::has_active_selection()
        || shown_text::open_copy_menu(state).is_some()
    {
        return Some("shown_text");
    }
    if tray_moving() || tray_menu_state().is_some() || tray_overflow_output().is_some() {
        return Some("tray_transient");
    }
    if notifications::events_pending() || open_notification_detail(state).is_some() {
        return Some("notifications_transient");
    }
    if desktop_rename().is_some() {
        return Some("desktop_rename");
    }
    if camera_awareness_overlay_visible(state)
        || display_confirmation_visible(state)
        || capture_indicator(state).is_some()
        || portal_indicators_active()
        || !portal_share_semantics::ring_stops(state).is_empty()
    {
        return Some("overlay_indicator");
    }
    if motion_wake().is_some()
        || surfaces_in_motion()
        || !super::window_bend::windows_kept_by_desktop_switch().is_empty()
        || !minimising_windows().is_empty()
    {
        return Some("motion");
    }
    if bar_settle_wait().is_some()
        || menu_catalog_settle_wait().is_some()
        || notification_settle_wait().is_some()
    {
        return Some("settle_wait");
    }
    if SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_some())
        || bar_button_press_is_carrying()
    {
        return Some("armed_button");
    }
    if persistent_state(state).dwell.on {
        return Some("dwell");
    }
    let generation = generation_state(state);
    if generation.locked() || generation.authentication.is_some() {
        return Some("locked_or_auth");
    }
    if generation.shell_focus.is_some() || generation.onscreen_keyboard_visible {
        return Some("focus_or_osk");
    }
    if generation.menu_output.is_some()
        || generation.window_menu.is_some()
        || generation.desktop_menu.is_some()
        || generation.bar_menu.is_some()
        || generation.status_menu.is_some()
        || generation.notification_center.is_some()
        || !generation.notifications.popups.is_empty()
        || generation.calendar.is_some()
        || generation.time_settings.is_some()
        || generation.settings.is_some()
        || generation.volume.is_some()
        || generation.feedback.is_some()
        || generation.warning_window.is_some()
        || generation.switcher.is_some()
    {
        return Some("open_panel_or_menu");
    }
    if generation.shutdown.is_some()
        || generation.cancel_restored_shutdown.is_some()
        || !generation.closing.is_empty()
        || generation.bar_open.is_some()
        || generation.peek.is_some()
        || generation.float.is_some()
        || generation.task_drag_hover.is_some()
        || generation.drag.is_some()
        || generation.pending_drag.is_some()
        || generation.resize.is_some()
        || generation.bar_drag.is_some()
        || generation.snip.is_some()
        || generation.portal_color.is_some()
        || generation.portal_picker.is_some()
        || generation.portal_print.is_some()
        || !generation.portal_print_completions.is_empty()
        || generation.portal_file_chooser.is_some()
        || generation.portal_wallpaper.is_some()
        || questions_waiting(&generation)
        || generation.widget_picker.is_some()
        || generation.autoscroll.is_some()
        || !generation.media_warnings.is_empty()
        || generation.ui_inventory.is_some()
        || !generation.launches.waiting.is_empty()
        || !generation.foreground_launches.is_empty()
        || !generation.attention_windows.is_empty()
        || !generation.attention_flash.is_empty()
        || !generation.window_recovery.windows.is_empty()
    {
        return Some("transient_state");
    }
    None
}

struct CachedIdleDescription {
    key: IdleReaderKey,
    inventory: WidgetInventoryPayload,
    has_clock_node: bool,
    clock_lines: Option<(String, String)>,
}

/// Collects screen-reader descriptions incrementally between broker requests so requests never
/// block on description.
/// Yields before each probe if a request waits, resuming on its snapshot and re-queueing another
/// description if answers arrived meanwhile.
#[derive(Default)]
pub(super) struct ReaderDescriptionCoalescer {
    pending: bool,
    immediate: bool,
    describing: Option<ShellInventoryCollection>,
    cached_idle: Option<CachedIdleDescription>,
    #[cfg(test)]
    probes_executed: usize,
    #[cfg(test)]
    last_idle_cache_miss: &'static str,
}

impl ReaderDescriptionCoalescer {
    pub(super) fn note_answer(&mut self, input: bool) {
        self.pending = true;
        self.immediate |= input;
    }

    pub(super) fn note_discarded(&mut self) {
        self.pending = true;
    }

    pub(super) fn work_while_idle(
        &mut self,
        state: &DesktopState,
        request_waiting: impl FnMut() -> bool,
    ) {
        self.work_while_idle_with(
            state,
            request_waiting,
            || crate::screen_reader::with_session(|session| session.wanted()).unwrap_or(false),
            seeddesk_core::clock::behaviour,
            |windows| {
                crate::screen_reader::with_session(|session| session.update(windows));
            },
        );
    }

    pub(super) fn work_while_idle_with(
        &mut self,
        state: &DesktopState,
        mut request_waiting: impl FnMut() -> bool,
        wanted: impl Fn() -> bool,
        now: impl Fn() -> Instant,
        mut publish: impl FnMut(Vec<WindowSnapshot>),
    ) -> usize {
        let mut published = 0;
        loop {
            if request_waiting() {
                return published;
            }
            if let Some(collection) = self.describing.as_mut() {
                #[cfg(test)]
                let probes_before = collection.probes_run();
                let more = collection.probe();
                #[cfg(test)]
                {
                    self.probes_executed += collection.probes_run() - probes_before;
                }
                if more {
                    continue;
                }
                let collection = self.describing.take().expect("a description in progress");
                let (described, inventory) = collection.finish();
                // A reader that left while this was collected hears nothing.
                if wanted() {
                    publish(reader_windows_from(&described, &inventory));
                    published += 1;
                    let blocker = if !inventory.nodes_complete {
                        Some("incomplete_inventory")
                    } else {
                        reader_idle_blocker(&described)
                    };
                    if blocker.is_none() {
                        let has_clock_node = inventory.nodes.iter().any(|node| {
                            draws(node, BAR_DRAW) && node.role == "button" && node.label == "Clock"
                        });
                        let clock_lines =
                            generation_state(&described).clock.map(locale_clock_lines);
                        self.cached_idle = Some(CachedIdleDescription {
                            key: IdleReaderKey::capture(&described),
                            inventory,
                            has_clock_node,
                            clock_lines,
                        });
                    } else {
                        #[cfg(test)]
                        {
                            self.last_idle_cache_miss = blocker.unwrap_or("none");
                        }
                        self.cached_idle = None;
                    }
                } else {
                    self.cached_idle = None;
                }
                continue;
            }
            if !self.pending {
                return published;
            }
            let input = self.immediate;
            self.pending = false;
            self.immediate = false;
            let is_wanted = wanted();
            match reader_description_due(state, input, is_wanted, now()) {
                ReaderDue::NotDue => {
                    if !is_wanted {
                        self.cached_idle = None;
                    }
                }
                ReaderDue::Update => {
                    retain_presented_notification_arrivals(state);
                    let miss = match self.cached_idle.as_mut() {
                        None => Some("no_cache"),
                        Some(cached) => {
                            if let Some(reason) = reader_idle_blocker(state) {
                                Some(reason)
                            } else if let Some(reason) = cached.key.mismatch_reason(state) {
                                Some(reason)
                            } else {
                                let new_clock_lines =
                                    generation_state(state).clock.map(locale_clock_lines);
                                if cached.has_clock_node && new_clock_lines != cached.clock_lines {
                                    cached.clock_lines = new_clock_lines;
                                    publish(reader_windows_from(state, &cached.inventory));
                                    published += 1;
                                }
                                None
                            }
                        }
                    };
                    if miss.is_none() {
                        continue;
                    }
                    #[cfg(test)]
                    {
                        self.last_idle_cache_miss = miss.unwrap_or("none");
                    }
                    self.cached_idle = None;
                    self.describing = Some(ShellInventoryCollection::start(
                        state.clone(),
                        READER_NODES,
                        false,
                    ));
                }
                ReaderDue::Fresh => {
                    self.cached_idle = None;
                    retain_presented_notification_arrivals(state);
                    self.describing = Some(ShellInventoryCollection::start(
                        state.clone(),
                        READER_NODES,
                        false,
                    ));
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn is_describing(&self) -> bool {
        self.describing.is_some()
    }

    #[cfg(test)]
    pub(super) fn probes_executed(&self) -> usize {
        self.probes_executed
    }

    #[cfg(test)]
    pub(super) fn reset_probes_executed(&mut self) {
        self.probes_executed = 0;
    }

    #[cfg(test)]
    pub(super) fn last_idle_cache_miss(&self) -> &'static str {
        self.last_idle_cache_miss
    }
}

fn is_reader_turn(request: &BrokerRequest) -> bool {
    matches!(
        request,
        BrokerRequest::Event {
            event: DesktopEvent::DesktopServiceRequest {
                source: DesktopServiceRequestSource::ActiveDesktop,
                body,
                descriptor: false,
                ..
            },
            ..
        } if is_reader_relay(body)
    )
}

/// Whether a call from this process's own threads is the screen reader's.
pub(super) fn is_reader_relay(body: &[u8]) -> bool {
    serde_json::from_slice::<crate::screen_reader::RelayCall>(body).is_ok_and(|call| {
        call == crate::screen_reader::RelayCall::ScreenReaderTurn {
            version: crate::screen_reader::RELAY_VERSION,
        }
    })
}

fn carry_out(response: DesktopResponse, policy: &DesktopPolicy) -> DesktopResponse {
    let DesktopResponse::Updated {
        mut state,
        action,
        samples,
    } = response
    else {
        return response;
    };
    let mut actions = vec![action];
    let requests = crate::screen_reader::with_session(|session| {
        std::iter::from_fn(|| session.take())
            .take(32)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    for request in requests {
        let accepted = reader_press_if(
            &mut state,
            &mut actions,
            policy,
            &request.target,
            &request.action,
            || request.valid(),
        );
        crate::screen_reader::with_session(|session| session.answer(request, accepted));
    }
    // A nudge also says access was just asked for: describe the shell now.
    DESCRIBED.with(|described| described.set(None));
    DesktopResponse::Updated {
        state,
        action: desktop_actions(actions),
        samples,
    }
}

#[cfg(test)]
pub(super) fn reader_press(
    state: &mut DesktopState,
    actions: &mut Vec<DesktopAction>,
    policy: &DesktopPolicy,
    target: &Target,
    action: &Action,
) -> bool {
    reader_press_if(state, actions, policy, target, action, || true)
}
pub(super) fn reader_press_if(
    state: &mut DesktopState,
    actions: &mut Vec<DesktopAction>,
    policy: &DesktopPolicy,
    target: &Target,
    action: &Action,
    valid: impl FnOnce() -> bool,
) -> bool {
    if !matches!(action, Action::Press | Action::ShowContextMenu) {
        // The shell's own fields take the person's typing, never a reader's
        // edit, and its values have no semantic setter.
        return false;
    }
    let route = InteractionRoute::of(state);
    if generation_state(state).portal_color.is_some()
        || route.pointer() != InteractionOwner::Shell
        || route.keyboard() != InteractionOwner::Shell
    {
        return false;
    }
    {
        let generation = generation_state(state);
        if generation.drag.is_some()
            || generation.pending_drag.is_some()
            || bar_button_press_is_carrying()
        {
            // A button the person is holding owns this gesture.
            return false;
        }
    }
    let Some((x, y)) = target.point() else {
        return false;
    };
    if !reader_windows(state)
        .iter()
        .any(|window| window.confirms(target, action))
    {
        return false;
    }
    if portal_share_semantics::is_stop(target.control_id.as_deref()) {
        if !valid() {
            return false;
        }
        let action = portal_share_semantics::press(state, target.control_id.as_deref());
        let accepted = action != DesktopAction::None;
        actions.push(action);
        return accepted;
    }
    // The control the reader named must still be the one a press there finds.
    let at = Point { x, y };
    let mut probe = state.clone();
    probe.pointer = at;
    let Some(hit) = shell_widget_inspection(&probe).and_then(|found| found.nodes.last().cloned())
    else {
        return false;
    };
    if serde_json::to_value(&hit.region).ok() != serde_json::to_value(&target.region).ok()
        || serde_json::to_value(&hit.sources).ok() != serde_json::to_value(&target.sources).ok()
    {
        return false;
    }
    if *action == Action::ShowContextMenu {
        let mut node = shell_ui_inventory_within(state, READER_NODES, false)
            .nodes
            .into_iter()
            .find(|node| {
                serde_json::to_value(&node.region).ok() == serde_json::to_value(&target.region).ok()
                    && serde_json::to_value(&node.sources).ok()
                        == serde_json::to_value(&target.sources).ok()
            });
        if let Some(node) = node.as_mut() {
            reader_facts(state, node);
        }
        if !node
            .as_ref()
            .is_some_and(|node| shell_context_menu_supported(state, node))
            || !valid()
        {
            return false;
        }
        let accepted = synthesized_button_click(state, actions, policy, at, CONTEXT_MENU_BUTTON);
        if accepted {
            refresh_scene(state);
            begin_shell_focus(state);
        }
        accepted
    } else {
        valid() && synthesized_click(state, actions, policy, at)
    }
}

/// One press and release of the primary button at `at`, answered through the
/// shell's ordinary request path, with its pointer put back afterwards. The
/// screen reader's press and the keyboard ring's are both this.
pub(super) fn synthesized_click(
    state: &mut DesktopState,
    actions: &mut Vec<DesktopAction>,
    policy: &DesktopPolicy,
    at: Point,
) -> bool {
    synthesized_button_click(state, actions, policy, at, LEFT_BUTTON)
}

/// One press and release of `button` at `at`, answered as
/// [`synthesized_click`] answers the primary one. The keyboard ring's Menu
/// key is the secondary button's click on the control it stands on.
pub(super) fn synthesized_button_click(
    state: &mut DesktopState,
    actions: &mut Vec<DesktopAction>,
    policy: &DesktopPolicy,
    at: Point,
    button: u32,
) -> bool {
    let real = state.pointer;
    let events = if let Some(action) = keyboard_synthesized_activation(state, at) {
        actions.push(action);
        // Use StateChanged to settle scene/region without forging a physical pointer event.
        vec![DesktopEvent::StateChanged]
    } else {
        let time = pointer_source_time().unwrap_or(InputTime {
            epoch: 0,
            micros: 0,
        });
        [
            DesktopPointerButtonState::Pressed,
            DesktopPointerButtonState::Released,
        ]
        .into_iter()
        .map(|button_state| DesktopEvent::PointerButton {
            origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Synthesized,
            position: at,
            button,
            state: button_state,
            source_time: time,
            press_sequence: 0,
            target_window: None,
        })
        .collect()
    };
    for event in events {
        match handle_request(
            BrokerRequest::Event {
                state: state.clone(),
                event,
            },
            policy,
        ) {
            DesktopResponse::Updated {
                state: next,
                action,
                ..
            } => {
                *state = next;
                actions.push(action);
            }
            _ => {
                state.set_pointer(real);
                return false;
            }
        }
    }
    state.set_pointer(real);
    true
}

/// A named secondary action is offered only where the existing pointer path
/// opens a menu about that target. Permission buttons never acquire another
/// ingress through this operation.
pub(super) fn shell_context_menu_supported(
    state: &DesktopState,
    node: &WidgetInventoryNode,
) -> bool {
    if grants_permission(node) {
        return false;
    }
    matches!(
        node.role.as_str(),
        "window_button" | "pinned_program_button" | "desktop_item"
    ) || (node.role == "list_item" && node.sources.contains(&WINDOW_LIST_DRAW.source()))
        || (node.sources.contains(&BAR_DRAW.source())
            && widget_region_bounds(&node.region).is_some_and(|bounds| {
                tray_item_boxes_on(state).iter().any(|(_, at, _)| {
                    widget_region_bounds(&WidgetRegion::logical(*at)) == Some(bounds)
                })
            }))
}

pub(super) fn request_shell_context_menu(state: &DesktopState, node: WidgetInventoryNode) {
    if shell_context_menu_supported(state, &node) {
        PENDING_CONTEXT.with(|pending| *pending.borrow_mut() = Some(node));
    }
}

fn context_press(
    state: &mut DesktopState,
    actions: &mut Vec<DesktopAction>,
    policy: &DesktopPolicy,
    node: &WidgetInventoryNode,
) {
    let route = InteractionRoute::of(state);
    if route.pointer() != InteractionOwner::Shell
        || route.keyboard() != InteractionOwner::Shell
        || !shell_context_menu_supported(state, node)
        || !ring_stops(state).iter().any(|current| current == node)
    {
        return;
    }
    let Some(rectangle) = widget_region_bounds(&node.region) else {
        return;
    };
    let at = Point {
        x: (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
        y: (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
    };
    if synthesized_button_click(state, actions, policy, at, CONTEXT_MENU_BUTTON) {
        refresh_scene(state);
        // Opening only opens: the next deliberate press chooses a menu row.
        begin_shell_focus(state);
    }
}

fn finish_context_press(response: DesktopResponse, policy: &DesktopPolicy) -> DesktopResponse {
    let Some(node) = PENDING_CONTEXT.with(|pending| pending.borrow_mut().take()) else {
        return response;
    };
    match response {
        DesktopResponse::Key {
            mut state,
            action,
            consumed,
            samples,
        } => {
            let mut actions = vec![action];
            context_press(&mut state, &mut actions, policy, &node);
            DesktopResponse::Key {
                state,
                action: desktop_actions(actions),
                consumed,
                samples,
            }
        }
        DesktopResponse::Updated {
            mut state,
            action,
            samples,
        } => {
            let mut actions = vec![action];
            context_press(&mut state, &mut actions, policy, &node);
            DesktopResponse::Updated {
                state,
                action: desktop_actions(actions),
                samples,
            }
        }
        other => other,
    }
}

pub(super) fn reader_windows(state: &DesktopState) -> Vec<WindowSnapshot> {
    retain_presented_notification_arrivals(state);
    let inventory = shell_ui_inventory_within(state, READER_NODES, false);
    reader_windows_from(state, &inventory)
}

pub(super) fn reader_windows_from(
    state: &DesktopState,
    inventory: &WidgetInventoryPayload,
) -> Vec<WindowSnapshot> {
    let nodes = &inventory.nodes;
    let mut children = vec![Vec::new(); nodes.len()];
    for (index, node) in nodes.iter().enumerate() {
        if let Some(parent) = node.parent.filter(|parent| *parent < index) {
            children[parent].push(index);
        }
    }
    let mut windows = Vec::new();
    let mut window_ids = BTreeSet::new();
    for (root, output_node) in nodes.iter().enumerate() {
        if output_node.parent.is_some() {
            continue;
        }
        let output = state
            .outputs
            .iter()
            .position(|output| output_node.region == WidgetRegion::logical(*output));
        let size = output
            .and_then(|index| state.outputs.get(index))
            .map_or((0, 0), |output| (output.width, output.height));
        for &top in &children[root] {
            if shows_an_application(&nodes[top]) {
                continue;
            }
            let mut order = Vec::new();
            let mut stack = vec![top];
            while let Some(index) = stack.pop() {
                order.push(index);
                stack.extend(children[index].iter().rev());
            }
            // Parents come before their children, so cutting the tail keeps a
            // whole tree; a surface cut short says it is incomplete.
            let complete =
                inventory.nodes_complete && order.len() <= seeddesk_ui::accessibility::MAX_NODES;
            order.truncate(seeddesk_ui::accessibility::MAX_NODES);
            let mut renumbered = BTreeMap::new();
            let mut surface = Vec::with_capacity(order.len());
            for index in order {
                let mut node = nodes[index].clone();
                node.parent = if index == top {
                    None
                } else {
                    node.parent
                        .and_then(|parent| renumbered.get(&parent).copied())
                };
                renumbered.insert(index, surface.len());
                reader_facts(state, &mut node);
                surface.push(node);
            }
            let focused = surface
                .iter()
                .any(|node| node.interaction.focused == Some(true));
            let title = surface[0].label.clone();
            let description = serde_json::json!({
                "nodes_complete": complete,
                "nodes": surface,
            });
            let id = surface_identity(output.unwrap_or(usize::MAX), &surface[0]);
            window_ids.insert(id);
            let mut window = WindowSnapshot::new(id, &title, focused, size, Some(&description));
            for node in &surface {
                if shell_context_menu_supported(state, node) {
                    if let Some(rectangle) = widget_region_bounds(&node.region) {
                        window.attach_context_menu((
                            (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
                                / f64::from(SCENE_UNITS_PER_PIXEL),
                            (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
                                / f64::from(SCENE_UNITS_PER_PIXEL),
                        ));
                    }
                }
                if node.role == "notification" {
                    for popup in notification_popup_layouts(state) {
                        if node.region == WidgetRegion::logical(popup.card.panel) {
                            if let Some(record) = generation_state(state)
                                .notifications
                                .items
                                .get(popup.record)
                            {
                                if let (Some(id), Some(nonce)) = (
                                    &node.control_id,
                                    notification_arrival_identity(&record.notification),
                                ) {
                                    window.arrival(id, nonce);
                                }
                            }
                        }
                    }
                }
            }
            windows.push(window);
        }
    }
    windows.extend(portal_share_semantics::reader_windows(
        state,
        &mut window_ids,
    ));
    windows
}

/// A window's surface is the application's, which describes itself.
fn shows_an_application(node: &WidgetInventoryNode) -> bool {
    node.role == "window"
        || node
            .sources
            .first()
            .is_some_and(|source| is_site(source, WINDOW_DRAW) || is_site(source, TITLE_BAR_DRAW))
}

fn is_site(source: &WidgetSource, site: WidgetSite) -> bool {
    *source == site.source()
}

fn draws(node: &WidgetInventoryNode, site: WidgetSite) -> bool {
    node.sources
        .first()
        .is_some_and(|source| is_site(source, site))
}

/// A surface keeps one window identity while it stands: the place that drew
/// it and the display it stands on.
fn surface_identity(output: usize, top: &WidgetInventoryNode) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
    };
    if let Some(source) = top.sources.first() {
        feed(source.file.as_bytes());
        feed(&source.line.to_le_bytes());
        feed(&source.column.to_le_bytes());
    }
    feed(top.role.as_bytes());
    if top.role == "notification" {
        if let Some(id) = &top.control_id {
            feed(id.as_bytes());
        }
    }
    feed(&output.to_le_bytes());
    hash
}

/// What only a screen reader is told about one control.
fn reader_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    if grants_permission(node) {
        // A reader says how this button is pressed, since a quick Enter
        // does not press it.
        node.label = format!("{}, hold Enter for one second", node.label);
    }
    if draws(node, PORTAL_PICKER_DRAW) && node.role == "list_item" {
        portal_card_facts(state, node);
    }
    if ring_stands_on(state, node) {
        node.interaction.focused = Some(true);
        return;
    }
    // A passphrase is a password, whatever else the diagnostics call it.
    if node.role == "text_field" && (draws(node, LOCK_DRAW) || draws(node, POLKIT_PROMPT_DRAW)) {
        node.role = "password-field".into();
        node.value = None;
        node.interaction.interactive = true;
        if draws(node, LOCK_DRAW) {
            let route = InteractionRoute::of(state);
            node.interaction.enabled = generation_state(state).lock.is_some_and(lock_field_is_live);
            node.interaction.focused = Some(route.keyboard() == InteractionOwner::Lock);
        }
        return;
    }
    if draws(node, MENU_SEARCH_DRAW) || draws(node, MENU_ROW_DRAW) {
        start_menu_facts(state, node);
        return;
    }
    if draws(node, SWITCHER_DRAW) && node.role == "list_item" {
        switcher_facts(state, node);
        return;
    }
    if draws(node, WINDOW_RECOVERY_DRAW) {
        if let Some(label) = window_recovery_reader_facts(state, &node.region, &node.role) {
            node.label = label;
        }
        return;
    }
    if draws(node, NOTIFICATION_DETAIL_DRAW) {
        if let Some(label) = notification_detail_reader_facts(state, &node.region, &node.role) {
            node.label = label;
        }
        return;
    }
    if draws(node, NOTIFICATION_CENTER_DRAW) {
        notification_center_facts(state, node);
        return;
    }
    if draws(node, NOTIFICATION_POPUP_DRAW) {
        notification_popup_facts(state, node);
        return;
    }
    if draws(node, SHUTDOWN_CONFIRMATION_DRAW) && node.role == "button" {
        shutdown_confirmation_facts(state, node);
        return;
    }
    if draws(node, DESKTOP_ITEM_DRAW) {
        desktop_item_facts(state, node);
        return;
    }
    if draws(node, MENU_PANEL_DRAW) && matches!(node.role.as_str(), "menu_item" | "checkbox_row") {
        menu_row_facts(state, node);
        return;
    }
    if draws(node, BAR_DRAW) && node.role == "button" && node.label == "Clock" {
        if let Some(time) = generation_state(state).clock {
            let (time, date) = locale_clock_lines(time);
            node.label = format!("{time}, {date}");
        }
    }
}

/// A menu the arrows walk has its lit row selected and holding the
/// keyboard, as the menu itself draws it.
fn menu_row_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let lit = open_bar_menu(state)
        .map(|(_, layout)| bar_menu_lit(state, &layout).map(|row| layout.rows[row].rectangle))
        .or_else(|| {
            open_desktop_menu(state).map(|(_, layout)| {
                desktop_menu_lit(state, &layout).map(|row| layout.rows[row].rectangle)
            })
        })
        .or_else(|| {
            open_status_menu(state).map(|(_, layout)| {
                status_menu_lit(state, &layout).map(|row| layout.rows[row].rectangle)
            })
        });
    let Some(lit) = lit else {
        // The window menu answers no keys, so none of its rows has them.
        return;
    };
    let standing = lit.is_some_and(|rectangle| node.region == WidgetRegion::logical(rectangle));
    node.interaction.selected = Some(standing);
    node.interaction.focused = Some(standing);
}

fn portal_card_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let Some(picker) = generation_state(state).portal_picker.clone() else {
        return;
    };
    let Some(layout) = portal_picker_layout(state, &picker) else {
        return;
    };
    if let Some(card) = layout
        .cards
        .iter()
        .find(|card| node.region == WidgetRegion::logical(card.rectangle))
    {
        node.interaction.selected = Some(
            picker.selected.as_ref() == Some(&card.choice)
                || picker.additional_selected.contains(&card.choice),
        );
    }
}

fn desktop_item_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let Some((_, output)) = desktop_output(state) else {
        return;
    };
    let (entries, total) = desktop_listing();
    let Some(tile) = desktop_grid(output, &entries, total)
        .into_iter()
        .find(|tile| node.region == WidgetRegion::logical(tile.rectangle))
    else {
        return;
    };
    node.label = match tile.entry.and_then(|index| entries.get(index)) {
        Some(entry) => {
            let name = String::from_utf8_lossy(&entry.name)
                .chars()
                .filter(|character| !character.is_control())
                .collect::<String>();
            if entry.directory {
                format!("{name}, folder")
            } else {
                name
            }
        }
        None => format!("{} more items", tile.remaining),
    };
}

/// The Start menu's field has the keyboard while nothing is typed and the
/// list stands on its first row; once either moves, the row the keyboard
/// stands on does, so a reader says the best match after every keystroke.
fn start_menu_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let Some((_, output)) = open_menu_output(state) else {
        return;
    };
    let session = menu_session();
    let field = session.query().is_empty() && session.selected == 0;
    // Alt+Tab keeps the menu visible while the switcher holds keyboard focus.
    let owns_keyboard = generation_state(state).switcher.is_none();
    if draws(node, MENU_SEARCH_DRAW) {
        node.interaction.focused = Some(field && owns_keyboard);
        return;
    }
    let Some(layout) = menu_layout(output) else {
        return;
    };
    let standing = layout
        .rows
        .iter()
        .find(|row| row.matched == session.selected)
        .is_some_and(|row| node.region == WidgetRegion::logical(row.rectangle));
    node.interaction.selected = Some(standing);
    node.interaction.focused = Some(standing && !field && owns_keyboard);
}

fn switcher_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let generation = generation_state(state);
    let Some(view) = generation
        .switcher
        .as_ref()
        .and_then(|switcher| switcher_view(state, switcher))
    else {
        return;
    };
    let Some(layout) = switcher_layout(view.shell, view.slots.len(), view.index, view.first) else {
        return;
    };
    let lit = view
        .index
        .checked_sub(layout.first)
        .and_then(|row| layout.rows.get(row))
        .is_some_and(|row| node.region == WidgetRegion::logical(row.row));
    node.interaction.selected = Some(lit);
    node.interaction.focused = Some(lit);
}

fn notification_text(notification: &crate::notifications::PublishedNotification) -> String {
    let mut text = String::new();
    for part in [
        notification.app_name.as_str(),
        notification.summary.as_str(),
        notification.body.as_str(),
    ] {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push_str(if text.ends_with(':') { " " } else { ": " });
        }
        text.push_str(part);
    }
    text.chars()
        .filter(|character| !character.is_control())
        .collect()
}

fn action_label(
    node: &mut WidgetInventoryNode,
    card: &NotificationCardLayout,
    notification: &crate::notifications::PublishedNotification,
) {
    for (rectangle, declared) in card.actions.iter().zip(&notification.actions) {
        if node.region == WidgetRegion::logical(*rectangle) && !declared.label.trim().is_empty() {
            node.label = declared.label.trim().to_owned();
        }
    }
}

fn notification_center_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let Some(layout) = notification_center_layout(state) else {
        return;
    };
    let snapshot = notification_center_snapshot(state);
    for row in &layout.rows {
        let Some(record) = snapshot.items.get(row.record) else {
            continue;
        };
        if node.region == WidgetRegion::logical(row.card.panel) && node.role != "panel" {
            node.label = notification_text(&record.notification);
            node.role = "list_item".into();
            let on = row.record == layout.selected;
            node.interaction.selected = Some(on);
            node.interaction.focused = Some(on);
            return;
        }
        action_label(node, &row.card, &record.notification);
    }
}

fn notification_popup_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let generation = generation_state(state);
    for popup in notification_popup_layouts(state) {
        let Some(record) = generation.notifications.items.get(popup.record) else {
            continue;
        };
        if node.region == WidgetRegion::logical(popup.card.panel) && node.role == "panel" {
            node.label = notification_text(&record.notification);
            node.role = "notification".into();
            node.control_id = Some(format!(
                "notification:{}:{}",
                record.notification.key.instance, record.notification.key.id
            ));
            return;
        }
        action_label(node, &popup.card, &record.notification);
    }
}

fn shutdown_confirmation_facts(state: &DesktopState, node: &mut WidgetInventoryNode) {
    let generation = generation_state(state);
    let Some(ShutdownState::Confirmation(confirmation)) = generation.shutdown.as_ref() else {
        return;
    };
    let index = shutdown_output_index(state, confirmation.output);
    let Some(layout) = state
        .outputs
        .get(index)
        .and_then(|output| shutdown_confirmation_layout(*output))
    else {
        return;
    };
    let chosen = match confirmation.choice {
        ShutdownConfirmationChoice::Cancel => layout.cancel,
        ShutdownConfirmationChoice::ShutDown => layout.shutdown,
    };
    node.interaction.focused = Some(node.region == WidgetRegion::logical(chosen));
}
