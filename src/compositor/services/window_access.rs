use super::*;
#[path = "window_access_drag.rs"]
mod drag;
use crate::desktop_protocol::{WindowOverlay, WindowOverlayInput};
use crate::window_access::{
    WindowFamily, WindowGeometry, WindowInfo, WindowInput, WindowInputDelivery,
    WindowInputReadiness, WindowInputUnit, WindowOperation, WindowSessionCommand,
    WindowSessionReply, WindowSessionStatus, MAX_SESSIONS,
};

const WINDOW_IN_PERSONS_USE: &str = "The person is using this window; the agent's input waits until they press Resume in the Mutator window.";

const WINDOW_CONTROL_PAUSED: &str = "Window control is paused; the agent waits until the person presses Resume in the Mutator window.";

const WINDOW_SESSION_UNSEEN: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub(super) struct RemoteInputOrigin {
    pub(super) session: String,
    pub(super) window: u64,
    pub(super) epoch: u64,
    pub(super) first_new_window: u64,
    expires: Instant,
}

pub(super) struct WindowSession {
    pub(super) id: String,
    family: WindowFamily,
    clipboard: Option<(WindowClipboardSource, Vec<String>)>,
    clipboard_revision: u64,
    drag: Option<drag::WindowDrag>,
    pending: Option<u64>,
    pending_popup: Option<PendingWindowPopup>,
    observed_popups: Vec<X11Surface>,
    picker: Option<u64>,
    /// The person paused control, locked the desktop or the grant ended:
    /// nothing of the agent's reaches the family, app calls included.
    paused: bool,
    /// The person is operating the window themselves. Their input wins: the
    /// agent's devices, commands and presses wait for Resume, while app calls
    /// that only read or call the app's functions continue.
    input_paused: bool,
    /// The controlling chat's title and colour, which its windows' badges
    /// and frames show.
    label: String,
    tint: u8,
    badge_presses: u64,
    detail: Option<String>,
    delivery: Option<WindowInputDelivery>,
    text_map: Option<input_text::TextMap>,
    last_seen: Instant,
    observed: BTreeSet<u64>,
    epoch: u64,
    devices: Vec<WindowDevices>,
    pub(super) pointer_window: Option<u64>,
    pub(super) pointer: crate::model::Point,
    pointer_delivery: Option<PointerDeliverySignature<WlSurface>>,
}

#[derive(Clone)]
struct PendingWindowPopup {
    id: u64,
    parent: u64,
    surface: X11Surface,
}

pub(super) struct WindowPopupOrigin {
    surface: X11Surface,
    parent: Option<X11Surface>,
}

pub(super) struct ConfirmedWindowPopup {
    session: String,
    parent: u64,
    surface: X11Surface,
}

pub(super) struct WindowDevices {
    seat: Seat<WaylandState>,
    client: Client,
    keyboard: KeyboardHandle<WaylandState>,
    pointer: PointerHandle<WaylandState>,
    buttons: Arc<Mutex<BTreeSet<u32>>>,
    enabled: bool,
    clipboard_sent: (u64, u64),
    clipboard_devices: Vec<WlDataDevice>,
}

impl WindowSession {
    pub(super) fn presentation(
        &self,
        state: &WaylandState,
    ) -> Vec<crate::window_access::RemoteWindowInput> {
        self.family
            .windows()
            .map(|window| crate::window_access::RemoteWindowInput {
                window,
                paused: self.input_held(),
                regions: state
                    .controlled_window_snapshot(window)
                    .map(|snapshot| {
                        std::iter::once(snapshot.rectangle)
                            .chain(snapshot.popups.into_iter().map(|popup| popup.rectangle))
                            .chain(
                                state
                                    .desktop_appearance
                                    .window_overlays
                                    .iter()
                                    .filter(|overlay| overlay.parent == window)
                                    .map(|overlay| overlay.rectangle),
                            )
                            .collect()
                    })
                    .unwrap_or_default(),
                pointer: (self.pointer_window == Some(window) && !self.input_held())
                    .then_some(self.pointer),
                label: self.label.clone(),
                tint: self.tint,
            })
            .collect()
    }
    fn new(id: &str, windows: &[WindowRecord], now: Instant) -> Self {
        Self {
            id: id.to_owned(),
            family: WindowFamily::default(),
            clipboard: None,
            clipboard_revision: 1,
            drag: None,
            pending: None,
            pending_popup: None,
            observed_popups: Vec::new(),
            picker: None,
            paused: false,
            input_paused: false,
            label: String::new(),
            tint: 0,
            badge_presses: 0,
            detail: None,
            delivery: None,
            text_map: None,
            last_seen: now,
            observed: windows.iter().map(|window| window.id).collect(),
            epoch: u64::from_str_radix(&Uuid::new_v4().simple().to_string()[..13], 16)
                .expect("UUID hex"),
            devices: Vec::new(),
            pointer_window: None,
            pointer: crate::model::Point::default(),
            pointer_delivery: None,
        }
    }

    fn dispatched(&mut self) {
        if let Some(delivery) = &mut self.delivery {
            delivery.completed += 1;
        }
    }

    pub(super) fn controls(&self, window: u64) -> bool {
        !self.input_held() && self.family.contains(window)
    }

    pub(super) fn input_held(&self) -> bool {
        self.paused || self.input_paused
    }

    pub(super) fn input_refusal(&self, window: u64) -> Option<&'static str> {
        if !self.family.contains(window) {
            Some("This window is not currently shared for control.")
        } else if self.paused {
            Some(WINDOW_CONTROL_PAUSED)
        } else if self.input_paused {
            Some(WINDOW_IN_PERSONS_USE)
        } else {
            None
        }
    }

    /// Refusal for describe/function app calls on `window`. Unlike device input, active user
    /// operation (`input_paused`) does not block these because they never use the person's input
    /// devices.
    pub(super) fn call_refusal(&self, window: u64) -> Option<&'static str> {
        if !self.family.contains(window) {
            Some("This window is not currently shared for control.")
        } else if self.paused {
            Some(WINDOW_CONTROL_PAUSED)
        } else {
            None
        }
    }
}

impl WaylandState {
    pub(super) fn window_context_keyboards(&self) -> Vec<KeyboardHandle<Self>> {
        self.window_sessions
            .iter()
            .filter_map(|session| session.devices.first())
            .chain(self.window_device_pool.iter())
            .map(|device| device.keyboard.clone())
            .collect()
    }

    pub(super) fn synchronize_window_keyboard_maps(&mut self, map: &str) -> Result<()> {
        for session in &mut self.window_sessions {
            session.text_map = None;
        }
        for client in self
            .window_sessions
            .iter()
            .filter(|session| !session.input_held())
            .flat_map(|session| &session.devices)
            .filter(|device| device.enabled)
            .map(|device| &device.client)
        {
            self.deliver_keyboard_map(client, map)?;
        }
        Ok(())
    }

    pub(super) fn input_seat(&self, resource: &wl_seat::WlSeat) -> Option<Seat<Self>> {
        let client = resource.client()?;
        self.window_sessions
            .iter()
            .filter(|session| !session.input_held())
            .flat_map(|session| &session.devices)
            .find(|device| device.enabled && device.client == client)
            .map(|device| device.seat.clone())
            .or_else(|| Seat::from_resource(resource))
    }

    pub(super) fn window_session_for_seat(&self, seat: &wl_seat::WlSeat) -> Option<String> {
        self.window_sessions
            .iter()
            .find(|session| {
                !session.input_held()
                    && session.devices.iter().any(|devices| {
                        devices.enabled && seat.client().as_ref() == Some(&devices.client)
                    })
            })
            .map(|session| session.id.clone())
    }

    fn session_claims_window(&self, session: &WindowSession, window: u64) -> bool {
        if session.family.contains(window) {
            return true;
        }
        let client = self
            .windows
            .iter()
            .find(|record| record.id == window)
            .and_then(WindowRecord::surface)
            .and_then(|surface| surface.client());
        client.is_some_and(|client| {
            session
                .devices
                .iter()
                .any(|devices| devices.client == client)
                || session.family.windows().any(|id| {
                    self.windows.iter().any(|record| {
                        record.id == id
                            && record
                                .surface()
                                .and_then(|surface| surface.client())
                                .is_some_and(|owner| owner == client)
                    })
                })
        })
    }

    fn window_owned_by_other(&self, session: &str, window: u64) -> bool {
        self.window_sessions
            .iter()
            .any(|other| other.id != session && self.session_claims_window(other, window))
    }

    pub(super) fn accept_window_handoff(
        &mut self,
        origin: &RemoteInputOrigin,
        target: u64,
        launched: bool,
    ) {
        if crate::clock::behaviour() >= origin.expires {
            return;
        }
        if self.window_owned_by_other(&origin.session, target) {
            return;
        }
        if let Some(session) = self.window_sessions.iter_mut().find(|session| {
            session.id == origin.session
                && session.epoch == origin.epoch
                && !session.input_held()
                && (launched || session.family.contains(origin.window))
        }) {
            if target >= origin.first_new_window {
                session.family.include(target);
            } else if !session.family.contains(target) && session.pending.is_none() {
                session.pending = Some(target);
            }
            self.windows_changed = true;
        }
    }

    fn remember_remote_input(
        &mut self,
        session: &WindowSession,
        window: u64,
        surface: WlSurface,
        serial: Serial,
    ) {
        // No hand holds what an agent pressed, so its release refreshes
        // nothing: this is evidence from the press alone.
        self.remember_physical_user_intent(serial, surface, None);
        if let Some(intent) = self.recent_user_intents.back_mut() {
            intent.remote = Some(RemoteInputOrigin {
                session: session.id.clone(),
                window,
                epoch: session.epoch,
                first_new_window: self.next_window_id,
                expires: crate::clock::behaviour() + Duration::from_secs(30),
            });
        }
    }

    /// Isolated snapshots contain only the selected surface tree and popups
    /// with an explicit parent chain. Sharing an X server is never ancestry.
    pub(super) fn controlled_window_snapshot(&self, id: u64) -> Option<WindowSnapshot> {
        let window = self
            .windows
            .iter()
            .find(|window| window.id == id && window.mapped && window.shell.alive())?;
        let surface = window.surface()?;
        let mut overlays = window_popup_offsets(&surface);
        if let WindowShell::X11(root) = &window.shell {
            let mut allowed = vec![root.clone()];
            allowed.extend(
                self.confirmed_window_popups
                    .iter()
                    .filter(|popup| {
                        popup.parent == id && popup.surface.alive() && popup.surface.is_mapped()
                    })
                    .map(|popup| popup.surface.clone()),
            );
            let candidates = self
                .xwayland
                .iter()
                .filter(|instance| instance.xwm.as_ref().map(X11Wm::id) == window.shell.xwm_id())
                .flat_map(|instance| &instance.override_redirect)
                .filter(|surface| surface.alive() && surface.is_mapped())
                .collect::<Vec<_>>();
            for _ in 0..crate::window_access::MAX_WINDOWS {
                let before = allowed.len();
                for popup in &candidates {
                    if !allowed.contains(popup)
                        && self.window_popup_origins.iter().any(|origin| {
                            origin.surface == **popup
                                && origin
                                    .parent
                                    .as_ref()
                                    .is_some_and(|parent| allowed.contains(parent))
                        })
                    {
                        allowed.push((*popup).clone());
                    }
                }
                if allowed.len() == before {
                    break;
                }
            }
            let origin = window.surface_origin();
            overlays.extend(
                candidates
                    .into_iter()
                    .filter(|popup| allowed.contains(popup))
                    .filter_map(|popup| Some((popup.wl_surface()?, popup.geometry().loc - origin))),
            );
        }
        self.window_snapshot(window, overlays)
    }

    pub(super) fn controlled_window_region(&self, id: u64) -> Option<Rect> {
        let snapshot = self.controlled_window_snapshot(id)?;
        let mut region = snapshot.rectangle;
        for rectangle in snapshot
            .popups
            .into_iter()
            .map(|popup| popup.rectangle)
            .chain(
                self.desktop_appearance
                    .window_overlays
                    .iter()
                    .filter(|overlay| overlay.parent == id)
                    .map(|overlay| overlay.rectangle),
            )
        {
            let x = region.x.min(rectangle.x);
            let y = region.y.min(rectangle.y);
            let right = region.right().max(rectangle.right());
            let bottom = region.bottom().max(rectangle.bottom());
            region = Rect {
                x,
                y,
                width: right - x,
                height: bottom - y,
            };
        }
        Some(region)
    }

    fn controlled_overlay_focus_at(
        &self,
        window: &WindowRecord,
        point: crate::model::Point,
    ) -> Option<(WlSurface, SmithayPoint<f64, Logical>)> {
        let snapshot = self.controlled_window_snapshot(window.id)?;
        // Popup origins stay in the window's own surface space, measured from
        // the anchor its client was told it stands at, so the point is taken
        // into that space through the placement the window is drawn with.
        let placement = snapshot.placement;
        let local = placement.to_surface(point);
        let in_window = SmithayPoint::<f64, Logical>::from((
            f64::from(placement.anchor.x) + local.x,
            f64::from(placement.anchor.y) + local.y,
        ));
        snapshot.popups.into_iter().find_map(|popup| {
            under_from_surface_tree(
                &popup.surface,
                in_window,
                popup.origin,
                WindowSurfaceType::ALL,
            )
            .map(|(surface, origin)| {
                (
                    surface,
                    SurfacePlacement::delivery_origin(point, in_window - origin.to_f64()),
                )
            })
        })
    }

    fn family_draws(&self, session: &WindowSession, surface: &WlSurface) -> bool {
        self.windows
            .iter()
            .any(|record| session.family.contains(record.id) && record.draws(surface))
            || session.family.windows().any(|id| {
                self.controlled_window_snapshot(id).is_some_and(|snapshot| {
                    snapshot
                        .popups
                        .iter()
                        .any(|popup| root_surface(surface) == popup.surface)
                })
            })
    }

    pub(super) fn complete_window_session_pick(
        &mut self,
        picker: u64,
        window: Option<u64>,
    ) -> bool {
        let Some(session) = self
            .window_sessions
            .iter_mut()
            .find(|session| session.picker == Some(picker))
        else {
            return false;
        };
        session.picker = None;
        session.pending = window;
        // A grant is three separate steps across two processes, and until this
        // is on the record a refusal afterwards cannot be told apart from a
        // selection that never happened.
        info!(
            event = "window_pick_completed",
            session = %session.id,
            window = window.unwrap_or_default(),
            selected = window.is_some()
        );
        true
    }

    /// Counts the person's press on the badge of `window`, for the chat that
    /// controls it; its Mutator brings that chat forward. A press on the
    /// locked desktop, or on a window no chat controls, counts for nothing.
    pub(crate) fn press_window_badge(&mut self, window: u64) {
        if self.desktop_appearance.scene_plane == ScenePlane::Exclusive {
            return;
        }
        if let Some(session) = self
            .window_sessions
            .iter_mut()
            .find(|session| session.family.contains(window))
        {
            session.badge_presses = session.badge_presses.saturating_add(1);
            info!(
                event = "window_badge_pressed",
                session = %session.id,
                window
            );
        }
    }

    /// Fast-path check read once per pointer report and press so a desktop with no shared window
    /// pays empty-list checks rather than hit testing.
    pub(super) fn any_window_is_controlled(&self) -> bool {
        self.window_sessions
            .iter()
            .any(|session| !session.input_held() && session.family.windows().next().is_some())
            || self
                .window_input_in_progress
                .iter()
                .any(|input| !input.paused)
    }

    pub(super) fn window_is_controlled(&self, window: u64) -> bool {
        self.window_sessions
            .iter()
            .any(|session| session.controls(window))
            || self
                .window_input_in_progress
                .iter()
                .any(|input| input.window == window && !input.paused)
    }

    /// Physical events share a client's protocol objects across all its windows, so check by
    /// client.
    pub(super) fn window_client_is_controlled(&self, window: u64) -> bool {
        let client = self
            .windows
            .iter()
            .find(|record| record.id == window)
            .and_then(WindowRecord::surface)
            .and_then(|surface| surface.client());
        let Some(client) = client else {
            return false;
        };
        self.window_sessions.iter().any(|session| {
            !session.input_held()
                && session
                    .devices
                    .iter()
                    .any(|device| device.enabled && device.client == client)
        }) || self.window_input_in_progress.iter().any(|input| {
            !input.paused
                && self
                    .windows
                    .iter()
                    .find(|record| record.id == input.window)
                    .and_then(WindowRecord::surface)
                    .and_then(|surface| surface.client())
                    .as_ref()
                    == Some(&client)
        })
    }

    pub(super) fn seat_may_control_surface(&self, seat: &Seat<Self>, surface: &WlSurface) -> bool {
        if seat == &self.seat {
            return true;
        }
        self.window_sessions.iter().any(|session| {
            !session.input_held()
                && session.devices.iter().any(|devices| &devices.seat == seat)
                && self.family_draws(session, surface)
        })
    }

    fn window_info(&self, window: u64, session: &WindowSession) -> Option<WindowInfo> {
        if let Some(popup) = session.pending_popup.as_ref().filter(|popup| {
            popup.id == window && popup.surface.alive() && popup.surface.is_mapped()
        }) {
            let rectangle = popup.surface.geometry();
            return Some(WindowInfo {
                window,
                title: format!("Popup: {}", bounded_window_title(popup.surface.title())),
                geometry: WindowGeometry {
                    epoch: session.epoch,
                    origin_x: 0,
                    origin_y: 0,
                    width: u32::try_from(rectangle.size.w).ok()?,
                    height: u32::try_from(rectangle.size.h).ok()?,
                    scale_percent: 100,
                },
                hidden: false,
                input_ready: false,
                input: WindowInputReadiness::default(),
            });
        }
        let record = self
            .windows
            .iter()
            .find(|record| record.id == window && record.shell.alive())?;
        let rectangle = self.controlled_window_region(window)?;
        let client_rectangle = record.client_rectangle();
        let client = record.surface()?.client()?;
        let enabled = self
            .desktop_appearance
            .gpu_scene
            .accepts_window_input(window)
            && session.controls(window)
            && record.mapped
            && session
                .devices
                .iter()
                .any(|devices| devices.client == client && devices.enabled);
        let pointer = enabled && self.pointer.client_pointers(&client).next().is_some();
        let keyboard = enabled && self.keyboard.client_keyboards(&client).next().is_some();
        let text = keyboard
            && session
                .devices
                .iter()
                .find(|devices| devices.client == client)
                .is_some_and(|devices| devices.keyboard.pressed_keys().is_empty());
        Some(WindowInfo {
            window,
            title: bounded_window_title(record.shell.title()),
            geometry: WindowGeometry::for_canvas(session.epoch, client_rectangle, rectangle),
            hidden: !record.presentation.shown,
            input_ready: pointer || keyboard,
            input: WindowInputReadiness {
                pointer,
                keyboard,
                text,
            },
        })
    }

    fn window_session_status(&self, session: &WindowSession, trusted: bool) -> WindowSessionStatus {
        WindowSessionStatus {
            session: session.id.clone(),
            epoch: session.epoch,
            phase: if session.picker.is_some() {
                "picking"
            } else if session.pending.is_some() {
                "confirmation"
            } else if session.input_held() {
                "paused"
            } else if session.family.windows().next().is_some()
                || self.awaiting_window_launch(session)
            {
                "active"
            } else {
                "off"
            }
            .to_owned(),
            // The agent keeps its window numbers while the person uses a
            // window: its app calls still reach them.
            windows: session
                .family
                .windows()
                .filter(|_| trusted || !session.paused)
                .filter_map(|window| self.window_info(window, session))
                .collect(),
            pending: if trusted {
                session
                    .pending
                    .and_then(|window| self.window_info(window, session))
            } else {
                None
            },
            detail: session.detail.clone(),
            input_paused: session.input_paused && !session.paused,
            badge_presses: session.badge_presses,
            label: session.label.clone(),
            tint: session.tint,
            held_keys: session
                .devices
                .first()
                .filter(|_| trusted || !session.input_held())
                .map(|devices| {
                    devices
                        .keyboard
                        .pressed_keys()
                        .into_iter()
                        .map(|code| code.raw() - 8)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                })
                .unwrap_or_default(),
            held_buttons: session
                .devices
                .first()
                .filter(|_| trusted || !session.input_held())
                .map(|devices| {
                    devices
                        .buttons
                        .lock()
                        .expect("window pointer state")
                        .iter()
                        .copied()
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn clear_window_device_input(&mut self, devices: &mut WindowDevices) {
        for code in devices.keyboard.pressed_keys() {
            devices.keyboard.input::<(), _>(
                self,
                code,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                input_time(),
                |_, _, _| FilterResult::Forward,
            );
        }
        // All client aliases share one logical pointer; release all held buttons before clearing
        // focus.
        let buttons = std::mem::take(&mut *devices.buttons.lock().expect("window pointer state"));
        for button in buttons {
            devices.pointer.button(
                self,
                &SeatButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: input_time(),
                    button,
                    state: ButtonState::Released,
                },
            );
        }
        devices.keyboard.unset_grab(self);
        devices
            .pointer
            .unset_grab(self, SERIAL_COUNTER.next_serial(), input_time());
        devices
            .keyboard
            .set_focus(self, None, SERIAL_COUNTER.next_serial());
        devices.pointer.motion(
            self,
            None,
            &SeatMotionEvent {
                location: (0.0, 0.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: input_time(),
            },
        );
        devices.pointer.frame(self);
    }

    /// Stop everything of the agent's: the person paused control, locked the
    /// desktop or the grant ended.
    fn suspend_window_session(&mut self, session: &mut WindowSession) {
        self.hold_window_input(session);
        session.paused = true;
    }

    /// Hand the family's input back to the person, who is operating it
    /// themselves. App calls that only describe or call functions go on.
    fn hold_window_input(&mut self, session: &mut WindowSession) {
        session.drag = None;
        if let Some(picker) = session.picker.take() {
            self.pending_client_events
                .push(DesktopEvent::WindowProcessPickCancelled { picker });
        }
        if !session.input_held() {
            session.epoch = session.epoch.saturating_add(1);
        }
        session.input_paused = true;
        session.pointer_window = None;
        for devices in &mut session.devices {
            self.return_window_device(devices);
        }
        self.windows_changed = true;
        self.redraw_requested.everything();
    }

    fn return_window_device(&mut self, devices: &mut WindowDevices) {
        if !devices.enabled {
            return;
        }
        devices.enabled = false;
        self.clear_window_device_input(devices);
        let map = self.keyboard_map(&self.keyboard.clone());
        if let Err(error) = self.deliver_keyboard_map(&devices.client, &map) {
            warn!(event = "window_keyboard_restore_failed", %error);
        }
        for instance in &mut self.xwayland {
            if instance.client.id() == devices.client.id() {
                instance.clipboard_stale = true;
            }
        }
    }

    fn retire_closed_window_devices(&mut self, session: &mut WindowSession) {
        let clients = session
            .family
            .windows()
            .filter_map(|id| {
                self.windows
                    .iter()
                    .find(|window| window.id == id)
                    .and_then(WindowRecord::surface)
                    .and_then(|surface| surface.client())
            })
            .collect::<Vec<_>>();
        let has_live_devices = session
            .devices
            .iter()
            .any(|devices| clients.contains(&devices.client));
        for (index, mut devices) in std::mem::take(&mut session.devices).into_iter().enumerate() {
            if clients.contains(&devices.client) {
                session.devices.push(devices);
                continue;
            }
            self.return_window_device(&mut devices);
            // Retain one reusable seat (without client input) in case an authenticated launch maps
            // a child after its source closes.
            if !has_live_devices && index == 0 {
                session.devices.push(devices);
            }
        }
    }

    fn recycle_window_devices(&mut self, session: &mut WindowSession) {
        if let Some(first) = std::mem::take(&mut session.devices).into_iter().next() {
            self.window_device_pool.push(first);
        }
    }

    fn prepare_window_devices(&mut self, session: &mut WindowSession, window: u64) -> Result<()> {
        let client = self
            .windows
            .iter()
            .find(|record| record.id == window && record.shell.alive())
            .and_then(WindowRecord::surface)
            .and_then(|surface| surface.client())
            .context("The shared window has closed or disconnected.")?;
        ensure!(
            !self.window_owned_by_other(&session.id, window),
            "Another chat already controls this application's input."
        );
        if session
            .devices
            .iter()
            .any(|devices| devices.client == client && devices.enabled)
        {
            return Ok(());
        }
        ensure!(
            session.devices.len() < crate::window_access::MAX_WINDOWS,
            "This session already contains the maximum number of input connections."
        );
        // Retire retained physical enter before another input context reuses this client's protocol
        // devices.
        for record in &mut self.windows {
            if record
                .surface()
                .and_then(|surface| surface.client())
                .as_ref()
                == Some(&client)
            {
                record.presentation.retain_focus = false;
            }
        }
        let focus = self.keyboard.current_focus();
        self.reconcile_retained_input(focus.as_ref());
        let pointer = self.pointer.current_focus();
        self.reconcile_retained_pointer(pointer.as_ref().map(|target| &target.0), input_time());
        // The application retains its original devices. Withdraw only physical
        // focus, before sending any independent input through those devices.
        if self
            .keyboard
            .current_focus()
            .and_then(|focus| focus.surface().client())
            .as_ref()
            == Some(&client)
        {
            self.keyboard
                .clone()
                .set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
        if self
            .pointer
            .current_focus()
            .and_then(|focus| focus.client())
            .as_ref()
            == Some(&client)
        {
            self.pointer.clone().motion(
                self,
                None,
                &SeatMotionEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: input_time(),
                    location: (
                        self.pointer_positions.input.x,
                        self.pointer_positions.input.y,
                    )
                        .into(),
                },
            );
            self.pointer.clone().frame(self);
        }
        if let Some(devices) = session
            .devices
            .iter_mut()
            .find(|devices| devices.client == client)
        {
            devices.enabled = true;
            return Ok(());
        }
        let devices = if let Some(shared) = session.devices.first() {
            WindowDevices {
                seat: shared.seat.clone(),
                client: client.clone(),
                keyboard: shared.keyboard.clone(),
                pointer: shared.pointer.clone(),
                buttons: Arc::clone(&shared.buttons),
                enabled: true,
                clipboard_sent: (0, 0),
                clipboard_devices: Vec::new(),
            }
        } else if let Some(mut devices) = self.window_device_pool.pop() {
            clear_data_device_selection(&self.display_handle, &devices.seat);
            devices.clipboard_sent = (0, 0);
            devices.clipboard_devices.clear();
            devices.client = client.clone();
            devices.enabled = true;
            devices
        } else {
            // Internal Smithay seat provides focus, key state, and grabs without exposing a Wayland
            // global.
            let mut seat = self.seat_state.new_seat("Window input context");
            let keyboard = seat
                .add_keyboard(
                    XkbConfig::default(),
                    self.keyboard_repeat.0,
                    self.keyboard_repeat.1,
                )
                .context("The independent keyboard could not be created.")?;
            let pointer = seat.add_pointer();
            WindowDevices {
                seat,
                client: client.clone(),
                keyboard,
                pointer,
                buttons: Arc::new(Mutex::new(BTreeSet::new())),
                enabled: true,
                clipboard_sent: (0, 0),
                clipboard_devices: Vec::new(),
            }
        };
        if session.devices.is_empty() {
            let map = self.keyboard_map(&self.keyboard.clone());
            devices.keyboard.set_keymap_from_string(self, map)?;
            devices
                .keyboard
                .set_modifier_state(ModifiersState::default());
        }
        session.devices.push(devices);
        Ok(())
    }

    pub(super) fn window_session_deadline(&self) -> Option<Instant> {
        self.window_sessions
            .iter()
            .map(|session| session.last_seen + WINDOW_SESSION_UNSEEN + Duration::from_millis(1))
            .chain(self.app_call_deadline())
            .min()
    }

    pub(super) fn maintain_window_sessions(&mut self) {
        if self.window_sessions.is_empty() {
            self.window_launch_origins.clear();
            return;
        }
        self.confirmed_window_popups.retain(|popup| {
            popup.surface.alive()
                && popup.surface.is_mapped()
                && self.window_sessions.iter().any(|session| {
                    session.id == popup.session && session.family.contains(popup.parent)
                })
        });
        let live = self
            .windows
            .iter()
            .filter(|window| window.shell.alive())
            .map(|window| window.id)
            .collect::<BTreeSet<_>>();
        let edges = self
            .windows
            .iter()
            .filter_map(|window| {
                window
                    .origin_parent
                    .flatten()
                    .map(|parent| (parent, window.id))
            })
            .collect::<Vec<_>>();
        let locked = self.desktop_appearance.scene_plane == ScenePlane::Exclusive;
        let owners = self
            .windows
            .iter()
            .filter_map(|window| {
                self.window_sessions
                    .iter()
                    .find(|session| self.session_claims_window(session, window.id))
                    .map(|session| (window.id, session.id.clone()))
            })
            .collect::<BTreeMap<_, _>>();
        let mut retained = Vec::new();
        for mut session in std::mem::take(&mut self.window_sessions) {
            let expired = crate::clock::behaviour_since(session.last_seen) > WINDOW_SESSION_UNSEEN;
            if expired || (locked && !session.paused) {
                self.suspend_window_session(&mut session);
            }
            if expired {
                self.recycle_window_devices(&mut session);
                continue;
            }
            // Reparenting an unrelated existing window is not an origin proof.
            let lost_window = session
                .family
                .windows()
                .any(|window| !live.contains(&window));
            let scoped_edges = edges
                .iter()
                .copied()
                .filter(|(_, child)| owners.get(child).is_none_or(|owner| owner == &session.id))
                .collect::<Vec<_>>();
            session.family.reconcile(&live, &scoped_edges);
            if lost_window {
                session.drag = None;
                for devices in &mut session.devices {
                    self.clear_window_device_input(devices);
                }
                session.pointer_window = None;
            }
            self.retire_closed_window_devices(&mut session);
            session.observed.retain(|id| live.contains(id));
            for window in &self.windows {
                if !session.observed.contains(&window.id)
                    && !session.family.contains(window.id)
                    && owners
                        .get(&window.id)
                        .is_none_or(|owner| owner == &session.id)
                    && session.pending.is_none()
                    && window.mapped
                    && window.shell.alive()
                    && session.family.windows().any(|allowed| {
                        self.windows.iter().any(|parent| {
                            parent.id == allowed
                                && parent.application_instance.is_some()
                                && parent.application_instance == window.application_instance
                        })
                    })
                {
                    session.pending = Some(window.id);
                    session.observed.insert(window.id);
                }
            }
            if session.pending_popup.as_ref().is_some_and(|popup| {
                !popup.surface.alive()
                    || !popup.surface.is_mapped()
                    || !session.family.contains(popup.parent)
            }) {
                session.pending_popup = None;
                session.pending = None;
            }
            if session.pending_popup.is_none()
                && session
                    .pending
                    .is_some_and(|pending| !live.contains(&pending))
            {
                session.pending = None;
            }
            self.maintain_window_drag(&mut session);
            self.suggest_window_popup(&mut session);
            if self.window_session_finished(&session) {
                self.suspend_window_session(&mut session);
                self.recycle_window_devices(&mut session);
                continue;
            }
            retained.push(session);
        }
        self.window_sessions = retained;
        for index in 0..self.window_sessions.len() {
            let mut session = self.window_sessions.remove(index);
            if !session.input_held() {
                session.detail = None;
                for window in session.family.windows().collect::<Vec<_>>() {
                    if let Err(error) = self.prepare_window_devices(&mut session, window) {
                        session.detail = Some(format!("{error:#}"));
                        break;
                    }
                }
                for client in session
                    .devices
                    .iter()
                    .map(|devices| devices.client.clone())
                    .collect::<Vec<_>>()
                {
                    self.offer_window_clipboard(&mut session, &client);
                }
            }
            self.window_sessions.insert(index, session);
        }
        self.window_launch_origins.retain(|_, origin| {
            self.window_sessions.iter().any(|session| {
                session.id == origin.session
                    && session.epoch == origin.epoch
                    && !session.input_held()
                    && crate::clock::behaviour() < origin.expires
            })
        });
        self.refresh_window_pointer_constraints();
    }

    fn refresh_window_pointer_constraints(&self) {
        if !self.pointer_constraints_asked {
            return;
        }
        for session in self
            .window_sessions
            .iter()
            .filter(|session| !session.input_held() && session.drag.is_none())
        {
            let Some(devices) = session.devices.iter().find(|devices| devices.enabled) else {
                continue;
            };
            let Some(focus) = devices.pointer.current_focus() else {
                continue;
            };
            let Some(record) = self
                .windows
                .iter()
                .find(|record| Some(record.id) == session.pointer_window && record.mapped)
            else {
                continue;
            };
            let location = devices.pointer.current_location();
            let point = crate::model::Point {
                x: location.x,
                y: location.y,
            };
            let hit = self
                .controlled_overlay_focus_at(record, point)
                .or_else(|| self.window_content_focus_at(record, point));
            if let Some((surface, origin)) = hit.filter(|(surface, _)| surface == &focus.0) {
                let _ = self.window_pointer_constraint(record, &surface, origin, point);
            } else {
                with_pointer_constraint(&focus.0, &self.pointer, |constraint| {
                    if let Some(constraint) = constraint {
                        if constraint.is_active() {
                            constraint.deactivate();
                        }
                    }
                });
            }
        }
    }

    fn window_pointer_constraint(
        &self,
        record: &WindowRecord,
        surface: &WlSurface,
        origin: SmithayPoint<f64, Logical>,
        point: crate::model::Point,
    ) -> Option<PointerLimit> {
        let client_scale = self.surface_client_scale(surface);
        // A fitted picture is shown scaled, so its region is measured through
        // the same placement it is drawn with and held to the picture alone.
        let placement = record.placement();
        let (origin, bounds, client_scale) = match record.content_picture() {
            Some(picture) => (
                SmithayPoint::from((
                    placement.origin.x.round() as i32,
                    placement.origin.y.round() as i32,
                )),
                picture.inner_rectangle(),
                client_scale / placement.scale,
            ),
            None => (
                origin.to_i32_round(),
                record.client_rectangle(),
                client_scale,
            ),
        };
        with_pointer_constraint(surface, &self.pointer, |constraint| {
            let constraint = constraint?;
            let region =
                pointer_constraint_region(constraint.region(), origin, bounds, client_scale);
            if self.desktop.manifest.policy.pointer_constraints
                != PointerConstraintPolicy::FocusedWindow
                || !pointer_constraint_may_be_granted(constraint.is_active(), &region, point)
            {
                if constraint.is_active() {
                    constraint.deactivate();
                }
                return None;
            }
            if !constraint.is_active() {
                constraint.activate();
            }
            Some(match &*constraint {
                PointerConstraint::Locked(_) => PointerLimit::Locked,
                PointerConstraint::Confined(_) => PointerLimit::Confined(region),
            })
        })
    }

    /// Physical interaction with a participating client wins before its input
    /// can race the agent. The first press releases its isolated input state;
    /// it can never become an agent consent press.
    pub(super) fn window_overlay_at(&self, point: crate::model::Point) -> Option<u64> {
        self.desktop_appearance
            .window_overlays
            .iter()
            .rev()
            .find(|overlay| {
                overlay.rectangle.contains(point)
                    && self
                        .windows
                        .iter()
                        .any(|window| window.id == overlay.parent && window.presentation.shown)
            })
            .map(|overlay| overlay.parent)
    }

    pub(super) fn pause_window_control_at(&mut self, window: u64) -> bool {
        let client = self
            .windows
            .iter()
            .find(|record| record.id == window)
            .and_then(WindowRecord::surface)
            .and_then(|surface| surface.client());
        let Some(client) = client else {
            return false;
        };
        let mut paused = false;
        let mut sessions = std::mem::take(&mut self.window_sessions);
        for session in &mut sessions {
            if session
                .devices
                .iter()
                .any(|devices| devices.enabled && devices.client == client)
            {
                self.hold_window_input(session);
                paused = true;
            }
        }
        self.window_sessions = sessions;
        paused
    }
}

impl Runtime {
    fn window_input_devices(
        &mut self,
        session: &mut WindowSession,
        window: u64,
        geometry: WindowGeometry,
        keyboard_required: bool,
    ) -> Result<usize> {
        ensure!(
            self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
            "Window control is paused while the desktop is locked."
        );
        if let Some(refusal) = session.input_refusal(window) {
            bail!(refusal);
        }
        let info = self
            .wayland
            .window_info(window, session)
            .context("The shared window has closed.")?;
        ensure!(
            info.geometry == geometry,
            "The window changed size. Take a fresh snapshot before sending input."
        );
        ensure!(
            self.wayland
                .desktop_appearance
                .gpu_scene
                .accepts_window_input(window),
            "The window is animating. Wait until it stops before sending input."
        );
        self.wayland.prepare_window_devices(session, window)?;
        let record = self
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window && record.mapped)
            .context("The shared window is not ready for input.")?;
        let client = record
            .surface()
            .and_then(|surface| surface.client())
            .context("The window is disconnected.")?;
        let index = session
            .devices
            .iter()
            .position(|devices| devices.client == client)
            .context("The independent input devices are unavailable.")?;
        let focus = record.shell.keyboard_focus_target();
        let devices = &session.devices[index];
        ensure!(
            !keyboard_required
                || self
                    .wayland
                    .keyboard
                    .client_keyboards(&client)
                    .next()
                    .is_some(),
            "The application has no connected keyboard. Check window status before trying again."
        );
        let keyboard = devices.keyboard.clone();
        if self
            .wayland
            .keyboard
            .client_keyboards(&client)
            .any(|keyboard| {
                !self
                    .wayland
                    .window_keyboard_focus
                    .iter()
                    .any(|(bound, _)| bound == &keyboard)
            })
        {
            let map = session
                .text_map
                .as_ref()
                .map(|map| map.wire.clone())
                .unwrap_or_else(|| self.wayland.keyboard_map(&keyboard));
            self.wayland.deliver_keyboard_map(&client, &map)?;
        }
        if self
            .wayland
            .desktop_appearance
            .window_overlays
            .iter()
            .any(|overlay| overlay.parent == window && overlay.keyboard)
        {
            keyboard.set_focus(&mut self.wayland, None, SERIAL_COUNTER.next_serial());
            return Ok(index);
        }
        if !keyboard.is_grabbed() {
            if keyboard.current_focus() != focus {
                session.devices[index].clipboard_sent = (0, 0);
            }
            keyboard.set_focus(&mut self.wayland, focus, SERIAL_COUNTER.next_serial());
        }
        ensure!(
            keyboard
                .current_focus()
                .is_some_and(|focus| self.wayland.family_draws(session, focus.surface())),
            "The keyboard target is outside the shared windows."
        );
        if let Some(focus) = keyboard.current_focus() {
            let keys = keyboard
                .pressed_keys()
                .into_iter()
                .flat_map(|code| (code.raw() - 8).to_ne_bytes())
                .collect::<Vec<_>>();
            let serial = SERIAL_COUNTER.next_serial();
            self.wayland
                .deliver_keyboard_enter(focus.surface(), &keys, serial);
            self.wayland.deliver_keyboard_modifiers(
                focus.surface(),
                keyboard.modifier_state(),
                serial,
            );
        }
        self.wayland.offer_window_clipboard(session, &client);
        Ok(index)
    }

    fn window_session_input(
        &mut self,
        session: &mut WindowSession,
        window: u64,
        geometry: WindowGeometry,
        events: &[WindowInput],
    ) -> Result<()> {
        let index = self.window_input_devices(
            session,
            window,
            geometry,
            events
                .iter()
                .any(|event| matches!(event, WindowInput::Key { .. })),
        )?;
        let keyboard = session.devices[index].keyboard.clone();
        let pointer = session.devices[index].pointer.clone();
        if let Some(overlay) = self
            .wayland
            .desktop_appearance
            .window_overlays
            .iter()
            .rev()
            .find(|overlay| overlay.parent == window)
            .cloned()
        {
            return self.window_session_overlay_input(
                session, window, geometry, &keyboard, &overlay, events,
            );
        }
        if events
            .iter()
            .any(|event| !matches!(event, WindowInput::Key { .. }))
        {
            ensure!(
                self.wayland.pointer
                    .client_pointers(&session.devices[index].client)
                    .next()
                    .is_some(),
                "The application has no connected pointer. Check window status before trying again."
            );
        }
        if session.pointer_window != Some(window) {
            session.pointer = crate::model::Point { x: 0.0, y: 0.0 };
            session.pointer_window = Some(window);
        }
        // Establish a surface-local pointer destination even when the first
        // operation is a key or button. This never uses the desktop hit test.
        self.move_window_session_pointer(session, window, &pointer, None)?;
        for event in events {
            match *event {
                WindowInput::Motion { x, y } => {
                    session.pointer = geometry.client_point(x, y);
                    self.move_window_session_pointer(session, window, &pointer, None)?;
                }
                WindowInput::RelativeMotion { dx, dy } => {
                    session.pointer = relative_window_point(session.pointer, geometry, dx, dy);
                    let scale = f64::from(geometry.scale_percent) / 100.0;
                    self.move_window_session_pointer(
                        session,
                        window,
                        &pointer,
                        Some((f64::from(dx) / scale, f64::from(dy) / scale)),
                    )?;
                }
                WindowInput::Button { button, pressed } => {
                    ensure!(
                        session.drag.is_some()
                            || pointer.current_focus().is_some_and(|surface| self
                                .wayland
                                .family_draws(session, &surface)),
                        "The pointer target is outside the shared windows."
                    );
                    {
                        let mut buttons = session.devices[index]
                            .buttons
                            .lock()
                            .expect("window pointer state");
                        if pressed {
                            buttons.insert(button);
                        } else {
                            buttons.remove(&button);
                        }
                    }
                    let serial = SERIAL_COUNTER.next_serial();
                    if pressed {
                        forget_seat_press(&session.devices[index].seat, PressSource::Pointer);
                        if let Some(surface) = pointer.current_focus() {
                            self.wayland.remember_remote_input(
                                session,
                                window,
                                surface.into(),
                                serial,
                            );
                        }
                    }
                    pointer.button(
                        &mut self.wayland,
                        &SeatButtonEvent {
                            serial,
                            time: input_time(),
                            button,
                            state: if pressed {
                                ButtonState::Pressed
                            } else {
                                ButtonState::Released
                            },
                        },
                    );
                    pointer.frame(&mut self.wayland);
                    if !pressed
                        && session.drag.is_some()
                        && session.devices.iter().all(|devices| {
                            devices
                                .buttons
                                .lock()
                                .expect("window pointer state")
                                .is_empty()
                        })
                    {
                        self.wayland.drop_window_drag(session);
                    }
                }
                WindowInput::Scroll {
                    horizontal,
                    vertical,
                } => {
                    // Keep discrete scroll frames separate; combining them breaks clients that use
                    // the first sample after enter/device change to init scroll counters.
                    for frame in window_scroll_frames(horizontal, vertical, input_time()) {
                        pointer.axis(&mut self.wayland, frame);
                        pointer.frame(&mut self.wayland);
                    }
                }
                WindowInput::Key { code, pressed } => {
                    let serial = SERIAL_COUNTER.next_serial();
                    forget_seat_press(
                        &session.devices[index].seat,
                        if pressed {
                            PressSource::KeyDown
                        } else {
                            PressSource::KeyUp
                        },
                    );
                    if pressed {
                        if let Some(focus) = keyboard.current_focus() {
                            self.wayland.remember_remote_input(
                                session,
                                window,
                                focus.surface().clone(),
                                serial,
                            );
                        }
                    }
                    keyboard.input::<(), _>(
                        &mut self.wayland,
                        (code + 8).into(),
                        if pressed {
                            KeyState::Pressed
                        } else {
                            KeyState::Released
                        },
                        serial,
                        input_time(),
                        |_, _, _| FilterResult::Forward,
                    );
                }
            }
            session.dispatched();
        }
        self.wayland.windows_changed = true;
        self.wayland.redraw_requested.everything();
        Ok(())
    }

    fn window_session_overlay_input(
        &mut self,
        session: &mut WindowSession,
        window: u64,
        geometry: WindowGeometry,
        keyboard: &KeyboardHandle<WaylandState>,
        overlay: &WindowOverlay,
        events: &[WindowInput],
    ) -> Result<()> {
        let content = self
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .context("The shared window has closed.")?
            .client_rectangle();
        session.pointer_window = Some(window);
        for (index, event) in events.iter().enumerate() {
            if !self
                .wayland
                .desktop_appearance
                .window_overlays
                .iter()
                .any(|live| live.id == overlay.id && live.parent == window)
            {
                // Still release private keyboard when a press closes a dialog; consume only
                // trailing releases so presses do not fall through.
                for devices in &mut session.devices {
                    self.wayland.clear_window_device_input(devices);
                }
                ensure!(
                    events[index..].iter().all(|event| matches!(
                        event,
                        WindowInput::Key { pressed: false, .. }
                            | WindowInput::Button { pressed: false, .. }
                    )),
                    "The dialog changed. Take a fresh snapshot before continuing."
                );
                for _ in &events[index..] {
                    session.dispatched();
                }
                break;
            }
            let point = |pointer: crate::model::Point| crate::model::Point {
                x: f64::from(content.x) + pointer.x,
                y: f64::from(content.y) + pointer.y,
            };
            let input = match *event {
                WindowInput::Motion { x, y } => {
                    session.pointer = geometry.client_point(x, y);
                    WindowOverlayInput::Pointer {
                        position: point(session.pointer),
                        button: None,
                    }
                }
                WindowInput::RelativeMotion { dx, dy } => {
                    session.pointer = relative_window_point(session.pointer, geometry, dx, dy);
                    WindowOverlayInput::Pointer {
                        position: point(session.pointer),
                        button: None,
                    }
                }
                WindowInput::Button { button, pressed } => WindowOverlayInput::Pointer {
                    position: point(session.pointer),
                    button: Some((
                        button,
                        if pressed {
                            DesktopPointerButtonState::Pressed
                        } else {
                            DesktopPointerButtonState::Released
                        },
                    )),
                },
                WindowInput::Scroll { vertical, .. } => {
                    ensure!(
                        overlay.rectangle.contains(point(session.pointer)),
                        "The pointer is outside the shared dialog."
                    );
                    WindowOverlayInput::Scroll {
                        vertical: f64::from(vertical),
                    }
                }
                WindowInput::Key { code, pressed } => {
                    let key = keyboard
                        .input(
                            &mut self.wayland,
                            (code + 8).into(),
                            if pressed {
                                KeyState::Pressed
                            } else {
                                KeyState::Released
                            },
                            SERIAL_COUNTER.next_serial(),
                            input_time(),
                            |_, modifiers, keysym| {
                                FilterResult::Intercept(KeyPress {
                                    press_serial: 0,
                                    keysym: keysym.modified_sym().raw(),
                                    other_modifiers: modifiers.iso_level3_shift
                                        || modifiers.iso_level5_shift,
                                    physical_modifiers: None,
                                    modifiers: ShortcutModifiers {
                                        ctrl: modifiers.ctrl,
                                        alt: modifiers.alt,
                                        shift: modifiers.shift,
                                        logo: modifiers.logo,
                                    },
                                    evdev_code: code,
                                    state: if pressed {
                                        ShortcutKeyState::Pressed
                                    } else {
                                        ShortcutKeyState::Released
                                    },
                                    broker_owned: false,
                                    remote: false,
                                    text: keysym
                                        .modified_sym()
                                        .key_char()
                                        .filter(|character| !character.is_control()),
                                })
                            },
                        )
                        .context("The dialog keyboard event could not be decoded.")?;
                    WindowOverlayInput::Key { key }
                }
            };
            self.dispatch_window_overlay_input(session, overlay.id, input);
            session.dispatched();
        }
        if !self
            .wayland
            .desktop_appearance
            .window_overlays
            .iter()
            .any(|live| live.id == overlay.id && live.parent == window)
        {
            for devices in &mut session.devices {
                self.wayland.clear_window_device_input(devices);
            }
        }
        self.wayland.windows_changed = true;
        self.wayland.redraw_requested.everything();
        Ok(())
    }

    fn move_window_session_pointer(
        &mut self,
        session: &mut WindowSession,
        window: u64,
        pointer: &PointerHandle<WaylandState>,
        relative: Option<(f64, f64)>,
    ) -> Result<()> {
        let record = self
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window && record.mapped)
            .context("The shared window has closed.")?;
        let region = record.client_rectangle();
        let mut point = crate::model::Point {
            x: f64::from(region.x) + session.pointer.x,
            y: f64::from(region.y) + session.pointer.y,
        };
        let hit = |point| {
            self.wayland
                .controlled_overlay_focus_at(record, point)
                .or_else(|| self.wayland.window_content_focus_at(record, point))
        };
        let previous = pointer.current_location();
        let resting = crate::model::Point {
            x: previous.x,
            y: previous.y,
        };
        let previous_focus = hit(resting).filter(|(surface, _)| {
            pointer
                .current_focus()
                .is_some_and(|focus| focus.0 == *surface)
        });
        let mut focus = hit(point);
        let mut locked = false;
        if session.drag.is_none() {
            if let Some((surface, origin)) = previous_focus.as_ref() {
                let limit = self
                    .wayland
                    .window_pointer_constraint(record, surface, *origin, resting);
                match limit {
                    Some(PointerLimit::Locked) => {
                        locked = true;
                        point = resting;
                        focus.clone_from(&previous_focus);
                    }
                    Some(PointerLimit::Confined(region)) => {
                        point = region.constrain(point, resting).unwrap_or(resting);
                        focus = hit(point);
                    }
                    None => {}
                }
            }
        }
        let delta = relative.unwrap_or((
            f64::from(region.x) + session.pointer.x - previous.x,
            f64::from(region.y) + session.pointer.y - previous.y,
        ));
        session.pointer = crate::model::Point {
            x: point.x - f64::from(region.x),
            y: point.y - f64::from(region.y),
        };
        if session.drag.is_none() && (delta.0 != 0.0 || delta.1 != 0.0) {
            let previous_focus = previous_focus
                .map(|hit| self.wayland.seat_pointer_focus(resting, hit))
                .map(|focus| {
                    (
                        input_delivery::PointerFocusTarget::shown_at(focus.surface, focus.scale),
                        SmithayPoint::from(focus.origin),
                    )
                });
            pointer.relative_motion(
                &mut self.wayland,
                previous_focus,
                &RelativeMotionEvent {
                    delta: delta.into(),
                    delta_unaccel: delta.into(),
                    utime: input_timestamp().as_micros(),
                },
            );
        }
        let focus = if session.drag.is_some() {
            self.wayland.move_window_drag(session, focus, point);
            None
        } else {
            focus
        };
        let requested = PointerDeliverySignature {
            location: point,
            focus: focus
                .clone()
                .map(|hit| self.wayland.seat_pointer_focus(point, hit)),
        };
        let actual_focus = pointer.current_focus().map(WlSurface::from);
        let awaiting_enter = focus.as_ref().is_some_and(|(surface, _)| {
            surface.client().is_some_and(|client| {
                self.wayland
                    .pointer
                    .client_pointers(&client)
                    .any(|pointer| {
                        !self
                            .wayland
                            .window_pointer_focus
                            .iter()
                            .any(|(bound, focus, _)| bound == &pointer && focus == surface)
                    })
            })
        });
        if locked {
            // Clear cached pointer delivery while locked so absolute position is re-sent when lock
            // ends, even if unchanged.
            session.pointer_delivery = None;
        } else if awaiting_enter
            || !pointer_delivery_is_redundant(
                session.pointer_delivery.as_ref(),
                actual_focus.as_ref(),
                &requested,
                pointer.is_grabbed(),
            )
        {
            // Skip redundant stationary motion: sending it before key/wheel toggles Xwayland out of
            // relative mode and resets client scroll counters.
            pointer.motion(
                &mut self.wayland,
                requested.focus.clone().map(|focus| {
                    (
                        input_delivery::PointerFocusTarget::shown_at(focus.surface, focus.scale),
                        SmithayPoint::from(focus.origin),
                    )
                }),
                &SeatMotionEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: input_time(),
                    location: (point.x, point.y).into(),
                },
            );
            session.pointer_delivery = Some(requested);
        }
        pointer.frame(&mut self.wayland);
        Ok(())
    }

    fn dispatch_window_overlay_input(
        &mut self,
        session: &WindowSession,
        overlay: u64,
        input: WindowOverlayInput,
    ) {
        // Keep input ownership visible via window_input_in_progress while session is temporarily
        // removed from the registry.
        self.wayland.window_input_in_progress = session.presentation(&self.wayland);
        self.dispatch_desktop_event(DesktopEvent::WindowOverlayInput { overlay, input });
    }

    fn window_session_text(
        &mut self,
        session: &mut WindowSession,
        window: u64,
        geometry: WindowGeometry,
        text: &str,
    ) -> Result<()> {
        let index = self.window_input_devices(session, window, geometry, true)?;
        let keyboard = session.devices[index].keyboard.clone();
        ensure!(
            keyboard.pressed_keys().is_empty(),
            "Release the agent's held keys before typing text."
        );
        if let Some(overlay) = self
            .wayland
            .desktop_appearance
            .window_overlays
            .iter()
            .rev()
            .find(|overlay| overlay.parent == window && overlay.keyboard)
            .cloned()
        {
            for character in text.chars() {
                ensure!(
                    self.wayland
                        .desktop_appearance
                        .window_overlays
                        .iter()
                        .any(|live| live.id == overlay.id && live.parent == window),
                    "The dialog changed. Take a fresh snapshot before continuing."
                );
                self.dispatch_window_overlay_input(
                    session,
                    overlay.id,
                    WindowOverlayInput::Key {
                        key: KeyPress {
                            press_serial: 0,
                            // Direct text has no accepted physical-key symbol.
                            keysym: 0,
                            other_modifiers: false,
                            physical_modifiers: None,
                            modifiers: ShortcutModifiers::default(),
                            evdev_code: match character {
                                '\n' | '\r' => 28,
                                '\t' => 15,
                                _ => 0,
                            },
                            state: ShortcutKeyState::Pressed,
                            broker_owned: false,
                            remote: false,
                            text: (!character.is_control()).then_some(character),
                        },
                    },
                );
                session.dispatched();
            }
            return Ok(());
        }
        let ordinary = self.wayland.keyboard_map(&keyboard);
        let modifiers = keyboard.modifier_state();
        let client = session.devices[index].client.clone();
        let map = input_text::TextMap::prepare(session.text_map.as_ref(), &ordinary, text)?;
        let strokes = text
            .chars()
            .map(|character| map.stroke(character))
            .collect::<Vec<_>>();
        let wire = map.wire.clone();
        session.text_map = Some(map);
        let result = (|| -> Result<()> {
            keyboard.set_keymap_from_string(&mut self.wayland, wire.clone())?;
            keyboard.set_modifier_state(ModifiersState::default());
            self.wayland.deliver_keyboard_map(&client, &wire)?;
            for stroke in strokes {
                stroke.select(&keyboard, &mut self.wayland);
                if let Some(focus) = keyboard.current_focus() {
                    self.wayland.deliver_keyboard_modifiers(
                        focus.surface(),
                        keyboard.modifier_state(),
                        SERIAL_COUNTER.next_serial(),
                    );
                }
                for state in [KeyState::Pressed, KeyState::Released] {
                    let serial = SERIAL_COUNTER.next_serial();
                    if state == KeyState::Pressed {
                        if let Some(focus) = keyboard.current_focus() {
                            self.wayland.remember_remote_input(
                                session,
                                window,
                                focus.surface().clone(),
                                serial,
                            );
                        }
                    }
                    keyboard.input::<(), _>(
                        &mut self.wayland,
                        stroke.code.into(),
                        state,
                        serial,
                        input_time(),
                        |_, _, _| FilterResult::Forward,
                    );
                }
                session.dispatched();
            }
            Ok(())
        })();
        keyboard
            .set_keymap_from_string(&mut self.wayland, ordinary.clone())
            .context("The independent keyboard layout could not be restored.")?;
        keyboard.set_modifier_state(modifiers);
        // Keep text symbols in the wire keymap for delayed X11 keymap queries; only restore the
        // logical layout.
        keyboard.with_xkb_state(&mut self.wayland, |mut state| {
            state.set_layout(smithay::input::keyboard::Layout(
                modifiers.serialized.layout_effective,
            ));
        });
        if let Some(focus) = keyboard.current_focus() {
            self.wayland.deliver_keyboard_modifiers(
                focus.surface(),
                keyboard.modifier_state(),
                SERIAL_COUNTER.next_serial(),
            );
        }
        result
    }

    #[cfg(test)]
    pub(super) fn dispatch_window_session_request(
        &mut self,
        id: &str,
        request: WindowSessionCommand,
        response: std::sync::mpsc::SyncSender<GenerationControlResponse>,
    ) {
        self.dispatch_window_session_request_with_files(id, request, Vec::new(), response);
    }

    /// Answer one window-session request; `files` are the files an app call
    /// passes, which the control connection already counted and checked.
    pub(super) fn dispatch_window_session_request_with_files(
        &mut self,
        id: &str,
        request: WindowSessionCommand,
        files: Vec<super::service_app_calls::PassedFile>,
        response: std::sync::mpsc::SyncSender<GenerationControlResponse>,
    ) {
        if let WindowSessionCommand::Operate {
            request:
                WindowOperation::AppCall {
                    window,
                    call,
                    files: named,
                },
        } = request
        {
            self.dispatch_app_call(id, window, call, (named, files), response);
            return;
        }
        let WindowSessionCommand::Operate {
            request: WindowOperation::Snapshot { window },
        } = &request
        else {
            send_window_session_response(&response, self.window_session_request(id, request));
            return;
        };
        let window = *window;
        let mut timing = crate::window_access::timing::Timing {
            operation: Some(crate::window_access::timing::Operation::Snapshot),
            request_received_ns: crate::window_access::timing::now_ns(),
            ..Default::default()
        };
        let mut raw = None;
        let prepared = (|| -> Result<PendingWindowSnapshot> {
            ensure!(
                !self.capture_encoder.occupied(),
                "Another picture is still being prepared. Try again when it finishes."
            );
            self.capture_encoder.prepare_worker()?;
            let reply = self.window_session_request_measured(id, request, &mut timing, &mut raw)?;
            let session = self
                .wayland
                .window_sessions
                .iter()
                .find(|session| session.id == id)
                .context("This window is no longer shared.")?;
            let geometry = reply
                .state
                .windows
                .iter()
                .find(|info| info.window == window)
                .context("The shared window has closed.")?
                .geometry;
            Ok(PendingWindowSnapshot {
                session: id.to_owned(),
                window,
                epoch: session.epoch,
                geometry,
                region: self
                    .wayland
                    .controlled_window_region(window)
                    .context("The shared window has closed.")?,
                reply,
                timing: timing.clone(),
                response: response.clone(),
            })
        })();
        match prepared {
            Ok(snapshot) => {
                let pixels = raw.expect("validated snapshot readback");
                if let Err(error) = self.capture_encoder.submit(CaptureEncodeJob {
                    destination: CaptureEncodeDestination::Snapshot(Box::new(snapshot)),
                    inputs: vec![(Vec::new(), CaptureEncodeInput::Pixels(pixels))],
                }) {
                    timing.reply_ready_ns = crate::window_access::timing::now_ns();
                    crate::window_access::timing::record(timing);
                    send_window_session_response(&response, Err(error));
                }
            }
            Err(error) => {
                timing.reply_ready_ns = crate::window_access::timing::now_ns();
                crate::window_access::timing::record(timing);
                send_window_session_response(&response, Err(error));
            }
        }
    }

    pub(super) fn finish_window_snapshot(
        &mut self,
        mut snapshot: PendingWindowSnapshot,
        result: std::result::Result<EncodedCaptureData, String>,
    ) {
        self.wayland.maintain_window_sessions();
        let accepted = (|| -> Result<WindowSessionReply> {
            ensure!(
                self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
                "Unlock the desktop before capturing a shared window."
            );
            let session = self
                .wayland
                .window_sessions
                .iter()
                .find(|session| {
                    session.id == snapshot.session
                        && session.epoch == snapshot.epoch
                        && session.controls(snapshot.window)
                })
                .context("This window is no longer shared for control.")?;
            let state = self.wayland.window_session_status(session, false);
            let current = state
                .windows
                .iter()
                .find(|info| info.window == snapshot.window)
                .context("The shared window has closed.")?;
            ensure!(self.wayland.controlled_window_region(snapshot.window)==Some(snapshot.region) && current.geometry==snapshot.geometry,"The shared window moved or resized while its picture was being prepared. Capture it again.");
            let EncodedCaptureData::Snapshot(image) = result.map_err(|error| anyhow!(error))?
            else {
                bail!("The shared picture is unavailable.");
            };
            snapshot.reply.image_png_base64 = Some(image);
            snapshot.reply.captured = Some(snapshot.window);
            Ok(snapshot.reply)
        })();
        snapshot.timing.reply_ready_ns = crate::window_access::timing::now_ns();
        snapshot.timing.succeeded = accepted.is_ok();
        let accepted = accepted.map(|mut reply| {
            reply.timing = Some(Box::new(snapshot.timing.clone()));
            reply
        });
        crate::window_access::timing::record(snapshot.timing);
        send_window_session_response(&snapshot.response, accepted);
    }

    pub(in crate::compositor) fn window_session_request(
        &mut self,
        id: &str,
        request: WindowSessionCommand,
    ) -> Result<WindowSessionReply> {
        use crate::window_access::timing::{self, Timing};
        let mut timing = Timing {
            operation: match &request {
                WindowSessionCommand::Operate { request } => Some(request.into()),
                _ => None,
            },
            request_received_ns: timing::now_ns(),
            ..Timing::default()
        };
        let mut result = self.window_session_request_measured(id, request, &mut timing, &mut None);
        timing.reply_ready_ns = timing::now_ns();
        timing.succeeded = result.as_ref().is_ok_and(|reply| reply.error.is_none());
        if let Ok(reply) = &mut result {
            timing.dispatch_complete = reply.delivery.as_ref().map(|value| value.complete);
            reply.timing = Some(Box::new(timing.clone()));
        }
        if timing.operation.is_some() {
            timing::record(timing);
        }
        result
    }

    fn window_session_request_measured(
        &mut self,
        id: &str,
        request: WindowSessionCommand,
        timing: &mut crate::window_access::timing::Timing,
        raw: &mut Option<ComposedRegion>,
    ) -> Result<WindowSessionReply> {
        self.wayland.maintain_window_sessions();
        let at = self
            .wayland
            .window_sessions
            .iter()
            .position(|session| session.id == id);
        let mut session = if let Some(at) = at {
            self.wayland.window_sessions.remove(at)
        } else {
            let releasing = matches!(
                request,
                WindowSessionCommand::Operate {
                    request: WindowOperation::Release
                }
            );
            ensure!(
                releasing
                    || matches!(
                        request,
                        WindowSessionCommand::Pick | WindowSessionCommand::Inspect
                    ),
                "No window has been shared with this chat."
            );
            ensure!(
                releasing || self.wayland.window_sessions.len() < MAX_SESSIONS,
                "All window-control sessions are in use."
            );
            WindowSession::new(id, &self.wayland.windows, crate::clock::behaviour())
        };
        session.last_seen = crate::clock::behaviour();
        self.wayland.window_input_in_progress = session.presentation(&self.wayland);
        session.delivery = match &request {
            WindowSessionCommand::Operate {
                request: WindowOperation::Input { events, .. },
            } => Some(WindowInputDelivery {
                unit: WindowInputUnit::Events,
                requested: events.len(),
                completed: 0,
                complete: false,
            }),
            WindowSessionCommand::Operate {
                request: WindowOperation::TypeText { text, .. },
            } => Some(WindowInputDelivery {
                unit: WindowInputUnit::Characters,
                requested: text.chars().count(),
                completed: 0,
                complete: false,
            }),
            _ => None,
        };
        let mut result = self.execute_window_session(&mut session, request, timing, raw);
        if let Err(error) = result.as_ref() {
            info!(
                event = "window_session_refused",
                session = %session.id,
                completed = session.delivery.as_ref().map_or(0, |delivery| delivery.completed),
                error = %format!("{error:#}")
            );
        }
        if session.delivery.is_some() {
            if result.is_err() {
                // An interrupted batch must never leave a modifier or drag held.
                for devices in &mut session.devices {
                    self.wayland.clear_window_device_input(devices);
                }
            }
            let mut delivery = session.delivery.take().expect("input operation");
            delivery.complete = result.is_ok();
            match &mut result {
                Ok(reply) => reply.delivery = Some(delivery),
                Err(error) => {
                    result = Ok(WindowSessionReply {
                        timing: None,
                        state: self.wayland.window_session_status(&session, false),
                        image_png_base64: None,
                        captured: None,
                        delivery: Some(delivery),
                        error: Some(format!("{error:#}")),
                        app_call: None,
                    });
                }
            }
        }
        self.wayland.window_input_in_progress.clear();
        if self.wayland.window_session_finished(&session) {
            self.wayland.suspend_window_session(&mut session);
            self.wayland.recycle_window_devices(&mut session);
        } else {
            self.wayland.window_sessions.push(session);
        }
        result
    }

    fn execute_window_session(
        &mut self,
        session: &mut WindowSession,
        command: WindowSessionCommand,
        timing: &mut crate::window_access::timing::Timing,
        raw: &mut Option<ComposedRegion>,
    ) -> Result<WindowSessionReply> {
        use crate::window_access::timing::now_ns;
        let trusted = !matches!(command, WindowSessionCommand::Operate { .. });
        let image_png_base64 = None;
        let captured = None;
        match command {
            WindowSessionCommand::Pick => {
                session.pending_popup = None;
                ensure!(
                    self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
                    "Unlock the desktop before selecting a window."
                );
                let picker = self.wayland.next_widget_pick_id;
                self.wayland.next_widget_pick_id = picker
                    .checked_add(1)
                    .context("The picker cannot allocate another selection.")?;
                session.pending = None;
                session.picker = Some(picker);
                // Publish the session before the generation can synchronously
                // refuse a picker that is already occupied.
                self.wayland
                    .pending_client_events
                    .push(DesktopEvent::WindowProcessPickRequested {
                        picker,
                        purpose: crate::desktop_protocol::WindowPickPurpose::AgentControl,
                    });
            }
            WindowSessionCommand::Inspect => {}
            WindowSessionCommand::Dismiss { window } => {
                if session.pending == Some(window) {
                    session.pending = None;
                    session.pending_popup = None;
                }
            }
            WindowSessionCommand::Label { label, tint } => {
                crate::window_access::validate_badge(&label, tint)?;
                if session.label != label || session.tint != tint {
                    session.label = label;
                    session.tint = tint;
                    self.wayland.windows_changed = true;
                }
            }
            WindowSessionCommand::Confirm {
                window,
                label,
                tint,
            } => {
                ensure!(
                    session.pending == Some(window),
                    "The window awaiting confirmation has changed."
                );
                crate::window_access::validate_badge(&label, tint)?;
                session.label = label;
                session.tint = tint;
                ensure!(
                    self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
                    "Unlock the desktop before sharing a window."
                );
                if let Some(popup) = session
                    .pending_popup
                    .as_ref()
                    .filter(|popup| popup.id == window)
                    .cloned()
                {
                    ensure!(
                        session.family.contains(popup.parent)
                            && popup.surface.alive()
                            && popup.surface.is_mapped(),
                        "The popup or its shared parent has closed."
                    );
                    ensure!(
                        self.wayland.confirmed_window_popups.len()
                            < crate::window_access::MAX_WINDOWS,
                        "Too many popups are shared at once."
                    );
                    self.wayland
                        .confirmed_window_popups
                        .push(ConfirmedWindowPopup {
                            session: session.id.clone(),
                            parent: popup.parent,
                            surface: popup.surface,
                        });
                    session.pending_popup = None;
                    session.pending = None;
                    session.paused = false;
                    session.input_paused = false;
                    session.epoch = session.epoch.saturating_add(1);
                    self.wayland.windows_changed = true;
                    return Ok(WindowSessionReply {
                        timing: None,
                        state: self.wayland.window_session_status(session, trusted),
                        image_png_base64: None,
                        captured: None,
                        delivery: None,
                        error: None,
                        app_call: None,
                    });
                }
                ensure!(
                    !self.wayland.window_owned_by_other(&session.id, window),
                    "Another chat already controls this window."
                );
                let mut family = session.family.clone();
                ensure!(
                    family.include(window) || family.contains(window),
                    "This session already contains the maximum number of windows."
                );
                let live = self
                    .wayland
                    .windows
                    .iter()
                    .filter(|record| record.shell.alive())
                    .map(|record| record.id)
                    .collect();
                let edges = self
                    .wayland
                    .windows
                    .iter()
                    .filter_map(|record| {
                        record
                            .origin_parent
                            .flatten()
                            .map(|parent| (parent, record.id))
                    })
                    .collect::<Vec<_>>();
                family.reconcile(&live, &edges);
                ensure!(!family.windows().any(|id| self.wayland.window_owned_by_other(&session.id, id)),
                    "Another chat controls a window in this family. Stop that chat's control before sharing it here.");
                self.wayland.prepare_window_devices(session, window)?;
                session.family = family;
                session.pending = None;
                session.paused = false;
                session.input_paused = false;
                session.epoch = session.epoch.saturating_add(1);
                self.wayland.windows_changed = true;
                info!(
                    event = "window_grant_confirmed",
                    session = %session.id,
                    window,
                    windows = session.family.windows().count()
                );
            }
            WindowSessionCommand::Resume => {
                ensure!(
                    self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
                    "Unlock the desktop before resuming control."
                );
                session.paused = false;
                session.input_paused = false;
                session.epoch = session.epoch.saturating_add(1);
                self.wayland.windows_changed = true;
            }
            WindowSessionCommand::Operate { request } => {
                request.validate()?;
                match request {
                    WindowOperation::Status => {}
                    WindowOperation::Release => {
                        self.wayland.suspend_window_session(session);
                        for devices in &session.devices {
                            smithay::wayland::selection::data_device::clear_data_device_selection(
                                &self.wayland.display_handle,
                                &devices.seat,
                            );
                        }
                        if let Some((source, _)) = session.clipboard.take() {
                            source.cancelled();
                        }
                        self.wayland
                            .confirmed_window_popups
                            .retain(|popup| popup.session != session.id);
                        session.pending_popup = None;
                        session.family = WindowFamily::default();
                        session.pending = None;
                        session.picker = None;
                        session.paused = false;
                        session.input_paused = false;
                    }
                    WindowOperation::Snapshot { window } => {
                        if let Some(refusal) = session.input_refusal(window) {
                            bail!(refusal);
                        }
                        let record = self
                            .wayland
                            .windows
                            .iter()
                            .find(|record| record.id == window && record.shell.alive())
                            .context("The shared window has closed.")?;
                        let region = self
                            .wayland
                            .controlled_window_region(record.id)
                            .context("The shared window has closed.")?;
                        *raw = Some(self.capture_controlled_window(window, region, timing)?);
                    }
                    WindowOperation::Input {
                        window,
                        geometry,
                        events,
                    } => {
                        timing.dispatch_started_ns = now_ns();
                        let result = self.window_session_input(session, window, geometry, &events);
                        timing.dispatch_finished_ns = now_ns();
                        result?;
                    }
                    WindowOperation::TypeText {
                        window,
                        geometry,
                        text,
                    } => {
                        timing.dispatch_started_ns = now_ns();
                        let result = self.window_session_text(session, window, geometry, &text);
                        timing.dispatch_finished_ns = now_ns();
                        result?;
                    }
                    // Authorization only: the caller sends the call to the
                    // window's provider once this answers.
                    WindowOperation::AppCall { window, call, .. } => {
                        ensure!(
                            self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive,
                            "App calls wait while the lock screen or a consent question is in front of the desktop."
                        );
                        // Commands and presses act as the person's own input
                        // would, so they wait while the person is using the
                        // window; describing and calling functions do not.
                        let refusal = match call {
                            seeddesk_ui::app_calls::Request::Describe
                            | seeddesk_ui::app_calls::Request::Function { .. } => {
                                session.call_refusal(window)
                            }
                            seeddesk_ui::app_calls::Request::Command { .. }
                            | seeddesk_ui::app_calls::Request::Press { .. } => {
                                session.input_refusal(window)
                            }
                        };
                        if let Some(refusal) = refusal {
                            bail!(refusal);
                        }
                        ensure!(
                            !self.wayland.app_call_pending(&session.id),
                            "The previous app call is still waiting for its answer."
                        );
                    }
                }
            }
        }
        Ok(WindowSessionReply {
            timing: None,
            state: self.wayland.window_session_status(session, trusted),
            image_png_base64,
            captured,
            delivery: None,
            error: None,
            app_call: None,
        })
    }
}

fn window_scroll_frames(
    horizontal: i32,
    vertical: i32,
    time: u32,
) -> impl Iterator<Item = smithay::input::pointer::AxisFrame> {
    use smithay::backend::input::{Axis, AxisSource};
    use smithay::input::pointer::AxisFrame;
    (0..horizontal.unsigned_abs().max(vertical.unsigned_abs())).map(move |step| {
        let x = if step < horizontal.unsigned_abs() {
            horizontal.signum()
        } else {
            0
        };
        let y = if step < vertical.unsigned_abs() {
            vertical.signum()
        } else {
            0
        };
        AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Horizontal, f64::from(x) * 15.0)
            .value(Axis::Vertical, f64::from(y) * 15.0)
            .v120(Axis::Horizontal, x * 120)
            .v120(Axis::Vertical, y * 120)
    })
}

fn relative_window_point(
    point: crate::model::Point,
    geometry: WindowGeometry,
    dx: i32,
    dy: i32,
) -> crate::model::Point {
    let scale = f64::from(geometry.scale_percent.max(1)) / 100.0;
    let left = f64::from(geometry.origin_x);
    let top = f64::from(geometry.origin_y);
    crate::model::Point {
        x: (point.x + f64::from(dx) / scale)
            .clamp(left, left + f64::from(geometry.width - 1) / scale),
        y: (point.y + f64::from(dy) / scale)
            .clamp(top, top + f64::from(geometry.height - 1) / scale),
    }
}

fn bounded_window_title(title: String) -> String {
    title.chars().take(256).collect()
}

fn input_timestamp() -> smithay::utils::Time<smithay::utils::Monotonic> {
    // Use behaviour_monotonic (libinput's clock) to match physical handback timestamps on shared
    // devices.
    smithay::utils::Time::<smithay::utils::Monotonic>::from(crate::clock::behaviour_monotonic())
}

fn input_time() -> u32 {
    input_timestamp().as_millis()
}

impl Drop for WindowSession {
    fn drop(&mut self) {
        if let Some((source, _)) = self.clipboard.take() {
            source.cancelled();
        }
    }
}

#[derive(Clone, PartialEq)]
enum WindowClipboardSource {
    Wayland(WlDataSource),
    X11(XwmId),
}

impl WindowClipboardSource {
    fn cancelled(&self) {
        if let Self::Wayland(source) = self {
            source.cancelled();
        }
    }
}

fn within_private_transfer_limits(mime_types: &[String]) -> bool {
    mime_types.len() <= 16 && mime_types.iter().all(|mime| mime.len() <= 256)
}

struct WindowClipboardOffer {
    session: String,
    epoch: u64,
    source: WindowClipboardSource,
    mime_types: Vec<String>,
}

impl WaylandState {
    fn window_data_devices(&self, client: &Client) -> Vec<WlDataDevice> {
        let mut objects = Vec::new();
        // The backend holds its lock inside the callback; inspect resources
        // only after collecting their identities and releasing that lock.
        let _ = self
            .display_handle
            .backend_handle()
            .with_all_objects_for(client.id(), |id| {
                if id.interface().name == WlDataDevice::interface().name && objects.len() < 64 {
                    objects.push(id);
                }
            });
        let mut devices = objects
            .into_iter()
            .filter_map(|id| WlDataDevice::from_id(&self.display_handle, id).ok())
            .collect::<Vec<_>>();
        devices.sort_by_key(|device| device.id().protocol_id());
        devices
    }

    fn offer_window_clipboard(&mut self, session: &mut WindowSession, client: &Client) {
        use smithay::reexports::wayland_server::protocol::wl_data_offer::WlDataOffer;
        let stamp = (session.epoch, session.clipboard_revision);
        let data_devices = self.window_data_devices(client);
        let Some(devices) = session
            .devices
            .iter_mut()
            .find(|devices| &devices.client == client)
        else {
            return;
        };
        if devices.clipboard_sent == stamp && devices.clipboard_devices == data_devices {
            return;
        }
        devices.clipboard_sent = stamp;
        devices.clipboard_devices = data_devices.clone();
        let offer = session
            .clipboard
            .as_ref()
            .map(|(source, mime_types)| ClipboardOffer {
                mime_types: mime_types.clone(),
                x11_owner: match source {
                    WindowClipboardSource::X11(xwm) => Some(*xwm),
                    _ => None,
                },
                x11_epoch: match source {
                    WindowClipboardSource::X11(xwm) => Some(self.x11_selection_epoch(*xwm)),
                    _ => None,
                },
            });
        for instance in &mut self.xwayland {
            if instance.client.id() == client.id() {
                offer_clipboard_to_server(instance, offer.as_ref());
            }
        }
        for device in data_devices {
            let Some((source, mime_types)) = &session.clipboard else {
                device.selection(None);
                continue;
            };
            let data = WindowClipboardOffer {
                session: session.id.clone(),
                epoch: session.epoch,
                source: source.clone(),
                mime_types: mime_types.clone(),
            };
            if let Ok(offer) = client.create_resource::<WlDataOffer, _, Self>(
                &self.display_handle,
                device.version(),
                data,
            ) {
                device.data_offer(&offer);
                for mime in mime_types {
                    offer.offer(mime.clone());
                }
                device.selection(Some(&offer));
            }
        }
    }

    /// Returns true if `client` belongs to a controlled launch (or its hosted content, or a paused
    /// session even on the lock screen) so its headless helpers cannot read the person's clipboard
    /// via data control.
    pub(super) fn launch_under_window_control(&self, client: &Client) -> bool {
        let Some((application_id, instance)) = self.transfer_principal(client) else {
            return false;
        };
        self.principal_under_window_control(&application_id, instance)
            || self.hosted_under_window_control(&application_id, instance)
    }

    pub(super) fn principal_under_window_control(
        &self,
        application_id: &str,
        instance: DesktopApplicationInstance,
    ) -> bool {
        self.window_sessions
            .iter()
            .flat_map(|session| session.family.windows())
            .filter_map(|id| {
                self.windows
                    .iter()
                    .find(|window| window.id == id)
                    .and_then(WindowRecord::surface)
                    .and_then(|surface| surface.client())
            })
            .any(|owner| {
                self.transfer_principal(&owner)
                    .is_some_and(|(application, launch)| {
                        application == application_id && launch == instance
                    })
            })
    }

    pub(super) fn window_clipboard_selection(
        &mut self,
        client: &Client,
        source: Option<WlDataSource>,
    ) -> bool {
        let Some(index) = self.window_sessions.iter().position(|session| {
            !session.input_held()
                && session.devices.iter().any(|devices| {
                    devices.enabled
                        && &devices.client == client
                        && devices
                            .keyboard
                            .current_focus()
                            .is_some_and(|focus| self.family_draws(session, focus.surface()))
                })
        }) else {
            return false;
        };
        let requested = source.clone().map(WindowClipboardSource::Wayland);
        let clipboard = match source {
            None => None,
            // The limits judge the offer as stated, before it is deduplicated,
            // so a long list of repeated names is refused without being walked
            // further.
            Some(source) => match with_source_metadata(&source, |metadata| {
                within_private_transfer_limits(&metadata.mime_types)
                    .then(|| distinct_mime_types(metadata.mime_types.clone()))
            }) {
                Ok(Some(mime_types)) => Some((WindowClipboardSource::Wayland(source), mime_types)),
                Ok(None) => {
                    // A refused copy is ignored: the launch keeps the copy it
                    // had, which is neither replaced nor announced again. A
                    // source that already is that copy stays it, untold.
                    let current = self.window_sessions[index]
                        .clipboard
                        .as_ref()
                        .is_some_and(|(old, _)| Some(old) == requested.as_ref());
                    if !current {
                        cancel_refused_data_source(&source);
                    }
                    return true;
                }
                Err(_) => None,
            },
        };
        let mut session = self.window_sessions.remove(index);
        if let Some((old, _)) = session.clipboard.take() {
            if Some(&old) != requested.as_ref() {
                old.cancelled();
            }
        }
        session.clipboard = clipboard;
        session.clipboard_revision = session.clipboard_revision.saturating_add(1);
        self.offer_window_clipboard(&mut session, client);
        self.window_sessions.insert(index, session);
        true
    }
}

impl
    Dispatch<
        smithay::reexports::wayland_server::protocol::wl_data_offer::WlDataOffer,
        WindowClipboardOffer,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &smithay::reexports::wayland_server::protocol::wl_data_offer::WlDataOffer,
        request: smithay::reexports::wayland_server::protocol::wl_data_offer::Request,
        data: &WindowClipboardOffer,
        _display: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_server::protocol::wl_data_offer;
        if let wl_data_offer::Request::Receive { mime_type, fd } = request {
            let allowed = state.window_sessions.iter().any(|session| {
                session.id == data.session
                    && session.epoch == data.epoch
                    && !session.input_held()
                    && session
                        .clipboard
                        .as_ref()
                        .is_some_and(|(source, _)| source == &data.source)
                    && session.devices.iter().any(|devices| {
                        devices.enabled
                            && &devices.client == client
                            && devices
                                .keyboard
                                .current_focus()
                                .is_some_and(|focus| state.family_draws(session, focus.surface()))
                    })
            });
            if allowed && data.mime_types.contains(&mime_type) {
                state.send_window_clipboard_source(data.source.clone(), mime_type, fd);
            }
        }
    }
}

impl WaylandState {
    pub(super) fn controlled_xwm(&self, xwm: XwmId) -> bool {
        self.window_sessions.iter().any(|session| {
            !session.input_held()
                && session.family.windows().any(|id| {
                    self.windows
                        .iter()
                        .any(|window| window.id == id && window.shell.xwm_id() == Some(xwm))
                })
        })
    }

    pub(super) fn set_window_x11_clipboard(
        &mut self,
        xwm: XwmId,
        mime_types: Option<&[String]>,
    ) -> bool {
        let Some(index) = self.window_sessions.iter().position(|session| {
            !session.input_held()
                && session.family.windows().any(|id| {
                    self.windows
                        .iter()
                        .any(|window| window.id == id && window.shell.xwm_id() == Some(xwm))
                })
        }) else {
            return false;
        };
        let held_by_this_server = self.window_sessions[index]
            .clipboard
            .as_ref()
            .is_some_and(|(source, _)| source == &WindowClipboardSource::X11(xwm));
        if mime_types.is_none() && !held_by_this_server {
            return true;
        }
        // An over-limit copy is ignored and leaves the launch's previous clipboard intact, except a
        // server-held copy is cleared because the server's clipboard already moved to the new
        // source.
        if !held_by_this_server
            && mime_types
                .as_ref()
                .is_some_and(|types| !within_private_transfer_limits(types))
        {
            return true;
        }
        let mut session = self.window_sessions.remove(index);
        if let Some((source, _)) = session.clipboard.take() {
            source.cancelled();
        }
        session.clipboard = mime_types
            .filter(|types| within_private_transfer_limits(types))
            .map(|types| (WindowClipboardSource::X11(xwm), types.to_vec()));
        session.clipboard_revision = session.clipboard_revision.saturating_add(1);
        for client in session
            .devices
            .iter()
            .map(|device| device.client.clone())
            .collect::<Vec<_>>()
        {
            self.offer_window_clipboard(&mut session, &client);
        }
        self.window_sessions.insert(index, session);
        true
    }

    pub(super) fn send_window_x11_clipboard(&mut self, xwm: XwmId, mime_type: String, fd: OwnedFd) {
        let held = self
            .window_sessions
            .iter()
            .find(|session| {
                !session.input_held()
                    && session.family.windows().any(|id| {
                        self.windows
                            .iter()
                            .any(|window| window.id == id && window.shell.xwm_id() == Some(xwm))
                    })
            })
            .and_then(|session| session.clipboard.clone());
        if let Some((source, types)) = held {
            if types.contains(&mime_type) && source != WindowClipboardSource::X11(xwm) {
                self.send_window_clipboard_source(source, mime_type, fd);
            }
        }
    }

    fn send_window_clipboard_source(
        &mut self,
        source: WindowClipboardSource,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match source {
            WindowClipboardSource::Wayland(source) => {
                if source.is_alive() {
                    source.send(mime_type, fd.as_fd());
                }
            }
            WindowClipboardSource::X11(xwm) => {
                self.read_x11_selection(SelectionTarget::Clipboard, xwm, mime_type, fd);
            }
        }
    }
}

impl WaylandState {
    /// Requests and maintenance retire the same completed grant. A picker,
    /// confirmation or authenticated future launch still needs its session.
    fn window_session_finished(&self, session: &WindowSession) -> bool {
        session.family.windows().next().is_none()
            && !self.awaiting_window_launch(session)
            && session.pending.is_none()
            && session.picker.is_none()
    }

    fn awaiting_window_launch(&self, session: &WindowSession) -> bool {
        self.window_launch_origins.values().any(|origin| {
            origin.session == session.id
                && origin.epoch == session.epoch
                && crate::clock::behaviour() < origin.expires
        })
    }

    fn suggest_window_popup(&mut self, session: &mut WindowSession) {
        session
            .observed_popups
            .retain(|popup| popup.alive() && popup.is_mapped());
        if session.pending.is_some()
            || session.picker.is_some()
            || session.observed_popups.len() >= crate::window_access::MAX_WINDOWS
        {
            return;
        }
        let allowed_surfaces = session
            .family
            .windows()
            .filter_map(|window| self.controlled_window_snapshot(window))
            .flat_map(|snapshot| snapshot.popups.into_iter().map(|popup| popup.surface))
            .collect::<Vec<_>>();
        for parent in session.family.windows() {
            let Some(window) = self.windows.iter().find(|window| window.id == parent) else {
                continue;
            };
            let Some(xwm) = window.shell.xwm_id() else {
                continue;
            };
            let candidate = self
                .xwayland
                .iter()
                .filter(|instance| instance.xwm.as_ref().map(X11Wm::id) == Some(xwm))
                .flat_map(|instance| &instance.override_redirect)
                .find(|popup| {
                    popup.alive()
                        && popup.is_mapped()
                        && !session.observed_popups.contains(popup)
                        && popup
                            .wl_surface()
                            .is_some_and(|surface| !allowed_surfaces.contains(&surface))
                });
            if let Some(surface) = candidate.cloned() {
                let id = self.next_window_id;
                self.next_window_id = self.next_window_id.saturating_add(1);
                session.observed_popups.push(surface.clone());
                session.pending_popup = Some(PendingWindowPopup {
                    id,
                    parent,
                    surface,
                });
                session.pending = Some(id);
                break;
            }
        }
    }

    pub(super) fn note_window_popup_origin(&mut self, surface: &X11Surface) {
        if self
            .window_popup_origins
            .iter()
            .any(|origin| origin.surface == *surface)
        {
            return;
        }
        // Freeze parent at first map so later WM_TRANSIENT_FOR changes or recycled XIDs cannot
        // grant authority.
        let parent = surface.is_transient_for().and_then(|id| {
            self.windows
                .iter()
                .filter_map(|window| match &window.shell {
                    WindowShell::X11(parent) => Some(parent),
                    _ => None,
                })
                .chain(
                    self.xwayland
                        .iter()
                        .flat_map(|instance| &instance.override_redirect),
                )
                .find(|parent| {
                    parent.alive()
                        && parent.xwm_id() == surface.xwm_id()
                        && parent.window_id() == id
                })
                .cloned()
        });
        self.window_popup_origins.push(WindowPopupOrigin {
            surface: surface.clone(),
            parent,
        });
    }

    #[cfg(test)]
    pub(in crate::compositor) fn notes_window_popup_origin(&self, window: u32) -> bool {
        self.window_popup_origins
            .iter()
            .any(|origin| origin.surface.window_id() == window)
    }

    pub(super) fn forget_controlled_popup(&mut self, surface: &X11Surface) {
        #[cfg(test)]
        {
            self.forget_controlled_popup_runs += 1;
        }
        self.window_popup_origins
            .retain(|origin| origin.surface.alive() && &origin.surface != surface);
        self.confirmed_window_popups
            .retain(|popup| &popup.surface != surface);
        for session in &mut self.window_sessions {
            session.observed_popups.retain(|popup| popup != surface);
            if session
                .pending_popup
                .as_ref()
                .is_some_and(|popup| &popup.surface == surface)
            {
                session.pending_popup = None;
                session.pending = None;
            }
        }
    }
}

pub(super) struct PendingWindowSnapshot {
    session: String,
    window: u64,
    epoch: u64,
    geometry: crate::window_access::WindowGeometry,
    region: Rect,
    reply: WindowSessionReply,
    pub(super) timing: crate::window_access::timing::Timing,
    response: std::sync::mpsc::SyncSender<GenerationControlResponse>,
}
pub(super) fn send_window_session_response(
    response: &std::sync::mpsc::SyncSender<GenerationControlResponse>,
    result: Result<WindowSessionReply>,
) {
    let reply = match result {
        Ok(reply) => GenerationControlResponse::WindowSession {
            version: GENERATION_CONTROL_VERSION,
            reply,
        },
        Err(error) => GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: format!("{error:#}"),
        },
    };
    let _ = response.try_send(reply);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_detents_preserve_both_axes_without_aggregating_steps() {
        for horizontal in -20i32..=20 {
            for vertical in -20i32..=20 {
                let frames = window_scroll_frames(horizontal, vertical, 123).collect::<Vec<_>>();
                assert_eq!(
                    frames.len(),
                    horizontal.unsigned_abs().max(vertical.unsigned_abs()) as usize
                );
                let mut totals = (0, 0);
                for frame in frames {
                    let (x, y) = frame.v120.unwrap();
                    assert!(x.abs() <= 120 && y.abs() <= 120);
                    assert!(x != 0 || y != 0);
                    assert_eq!(frame.axis, (f64::from(x) / 8.0, f64::from(y) / 8.0));
                    assert_eq!(frame.time, 123);
                    totals.0 += x;
                    totals.1 += y;
                }
                assert_eq!(totals, (horizontal * 120, vertical * 120));
            }
        }
    }

    #[test]
    fn relative_pointer_coordinates_respect_capture_scale_and_origin() {
        let geometry = WindowGeometry {
            epoch: 1,
            origin_x: -20,
            origin_y: -10,
            width: 100,
            height: 80,
            scale_percent: 50,
        };
        assert_eq!(
            relative_window_point(crate::model::Point::default(), geometry, 5, 10),
            crate::model::Point { x: 10.0, y: 20.0 }
        );
        assert_eq!(
            relative_window_point(crate::model::Point::default(), geometry, -4096, 4096),
            geometry.client_point(0, 79)
        );
    }

    #[test]
    fn independent_input_context_has_no_client_advertisement() {
        let mut seats = SeatState::<WaylandState>::new();
        let mut seat = seats.new_seat("test input context");
        seat.add_keyboard(XkbConfig::default(), 500, 25).unwrap();
        seat.add_pointer();
        assert!(seat.global().is_none());
    }
}
