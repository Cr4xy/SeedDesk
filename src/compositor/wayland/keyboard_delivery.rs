//! Live capture protocol objects and focus-scoped delivery. Policy lives in the
//! generation; an object is only a request, never permission to change focus.
use super::*;
use crate::desktop_protocol::{
    KeyboardDeliveryLease, KeyboardDeliveryOwner, KeyboardDeliveryProtocol,
    KeyboardDeliveryRelease, KeyboardDeliveryRequest, KeyboardDeliveryState,
    MAX_KEYBOARD_DELIVERY_REQUESTS,
};
use smithay::reexports::wayland_protocols::{
    wp::keyboard_shortcuts_inhibit::zv1::server::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::{self, ZwpKeyboardShortcutsInhibitManagerV1},
        zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
    },
    xwayland::keyboard_grab::zv1::server::{
        zwp_xwayland_keyboard_grab_manager_v1::{self, ZwpXwaylandKeyboardGrabManagerV1},
        zwp_xwayland_keyboard_grab_v1::{self, ZwpXwaylandKeyboardGrabV1},
    },
};
use smithay::reexports::wayland_server::{
    backend::{ClientId, GlobalId},
    DataInit, Dispatch, GlobalDispatch, New,
};

enum DeliveryObject {
    Native(ZwpKeyboardShortcutsInhibitorV1),
    Xwayland(ZwpXwaylandKeyboardGrabV1),
}
impl DeliveryObject {
    fn alive(&self) -> bool {
        match self {
            Self::Native(o) => o.is_alive(),
            Self::Xwayland(o) => o.is_alive(),
        }
    }
    fn protocol(&self) -> KeyboardDeliveryProtocol {
        match self {
            Self::Native(_) => KeyboardDeliveryProtocol::ShortcutsInhibit,
            Self::Xwayland(_) => KeyboardDeliveryProtocol::XwaylandGrab,
        }
    }
    fn active(&self) {
        if let Self::Native(o) = self {
            o.active();
        }
    }
    fn inactive(&self) {
        if let Self::Native(o) = self {
            o.inactive();
        }
    }
}
struct DeliveryRequest {
    id: u64,
    object: DeliveryObject,
    surface: WlSurface,
    seat: Seat<WaylandState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DeliveryRoute {
    pub(super) request: Option<u64>,
    pub(super) epoch: u64,
}

pub(super) struct KeyboardDeliveryObjects {
    _globals: [GlobalId; 2],
    next_id: u64,
    requests: Vec<DeliveryRequest>,
    pub(super) observed: KeyboardDeliveryState,
    pub(super) lease: Option<KeyboardDeliveryLease>,
    pub(super) pending: Option<KeyboardDeliveryLease>,
    delivered: HashSet<Keycode>,
    pub(super) modifiers_need_sync: bool,
}
impl KeyboardDeliveryObjects {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _globals: [
                display
                    .create_global::<WaylandState, ZwpKeyboardShortcutsInhibitManagerV1, _>(1, ()),
                display.create_global::<WaylandState, ZwpXwaylandKeyboardGrabManagerV1, _>(1, ()),
            ],
            next_id: 1,
            requests: Vec::new(),
            lease: None,
            pending: None,
            delivered: HashSet::new(),
            modifiers_need_sync: false,
            observed: KeyboardDeliveryState {
                epoch: 1,
                approval_epoch: 1,
                ..Default::default()
            },
        }
    }
}

impl WaylandState {
    fn allocate_delivery_id(&mut self) -> Option<u64> {
        let id = self.keyboard_delivery.next_id;
        self.keyboard_delivery.next_id = id.checked_add(1)?;
        Some(id)
    }
    fn admit_delivery_request(&mut self, request: DeliveryRequest, client: &Client) {
        let physical = request.seat == self.seat;
        let own_surface = request.surface.client().as_ref() == Some(client);
        let trusted_xserver = !matches!(request.object, DeliveryObject::Xwayland(_))
            || self.xwayland.iter().any(|server| server.client == *client);
        // Both protocols permit a denied request. Keep the newly initialized
        // object inert when the bounded inventory is full; another client's
        // requests must never disconnect this application or private X server.
        if self.keyboard_delivery.requests.len() >= MAX_KEYBOARD_DELIVERY_REQUESTS {
            return;
        }
        if physical && own_surface && trusted_xserver {
            if self.keyboard_delivery.lease.is_none() {
                // An old queued enable gesture cannot approve a newly created
                // request. A live lease retains its independent delivery epoch.
                self.keyboard_delivery.pending = None;
                self.keyboard_delivery.observed.epoch =
                    self.keyboard_delivery.observed.epoch.saturating_add(1);
            }
            self.keyboard_delivery.requests.push(request);
            self.pending_client_events.push(DesktopEvent::StateChanged);
        }
    }
    fn forget_delivery_request(&mut self, id: u64) {
        if self
            .keyboard_delivery
            .lease
            .is_some_and(|lease| lease.request == id)
        {
            self.stop_keyboard_delivery(false, false);
        }
        self.keyboard_delivery
            .requests
            .retain(|request| request.id != id);
        self.pending_client_events.push(DesktopEvent::StateChanged);
    }

    /// Called outside Smithay's keyboard mutex, after native focus/lifetime work.
    pub(super) fn refresh_keyboard_delivery(&mut self) {
        if self.keyboard_delivery.requests.is_empty()
            && self.keyboard_delivery.observed.requests.is_empty()
        {
            return;
        }
        let focus = self.keyboard.current_focus();
        let grabbed = self.keyboard.is_grabbed();
        let facts = self
            .keyboard_delivery
            .requests
            .iter()
            .filter_map(|request| {
                if !request.object.alive() || !request.surface.alive() {
                    return None;
                }
                let window = self.windows.iter().find(|window| {
                    window.shell.alive()
                        && window
                            .shell
                            .keyboard_focus_target()
                            .is_some_and(|target| target.surface() == &request.surface)
                })?;
                Some(KeyboardDeliveryRequest {
                    id: request.id,
                    owner: KeyboardDeliveryOwner {
                        instance: window.application_instance,
                        connection: window.client_connection,
                    },
                    window: window.id,
                    protocol: request.object.protocol(),
                    focused: focus
                        .as_ref()
                        .is_some_and(|target| target.surface() == &request.surface)
                        && self.focused_window == Some(window.id),
                    available: window.presented()
                        && !grabbed
                        && !self.window_client_is_controlled(window.id)
                        && self
                            .desktop_appearance
                            .gpu_scene
                            .accepts_window_input(window.id)
                        && !self.desktop_appearance.lock_screen
                        && !self.desktop_power.lock_required,
                })
            })
            .collect::<Vec<_>>();
        if self.keyboard_delivery.lease.is_some_and(|lease| {
            lease.keyboard_epoch != self.desktop_keyboard.epoch
                || !facts.iter().any(|request| {
                    request.id == lease.request && request.available && request.focused
                })
        }) {
            // Only focus loss, unmap and object destruction are implicit in
            // this protocol. Policy suspension with focus still present is
            // announced, for example a competing grab or controlled window.
            let implicit = self.keyboard_delivery.lease.is_none_or(|lease| {
                facts
                    .iter()
                    .find(|request| request.id == lease.request)
                    .is_none_or(|request| {
                        !request.focused
                            || !self
                                .windows
                                .iter()
                                .any(|window| window.id == request.window && window.presented())
                    })
            });
            self.stop_keyboard_delivery(false, !implicit);
        }
        if self.keyboard_delivery.observed.requests != facts {
            self.keyboard_delivery.observed.requests = facts;
            self.pending_client_events.push(DesktopEvent::StateChanged);
        }
        self.keyboard_delivery
            .requests
            .retain(|request| request.object.alive() && request.surface.alive());
    }

    pub(super) fn delivery_route(&self) -> Option<DeliveryRoute> {
        Some(DeliveryRoute {
            request: self.keyboard_delivery.lease.map(|lease| lease.request),
            epoch: self.keyboard_delivery.observed.epoch,
        })
    }

    pub(super) fn adopt_keyboard_delivery(
        &mut self,
        lease: Option<KeyboardDeliveryLease>,
        neutral: bool,
    ) {
        self.refresh_keyboard_delivery();
        let accepted = lease.filter(|lease| {
            lease.epoch == self.keyboard_delivery.observed.epoch
                && lease.keyboard_epoch == self.desktop_keyboard.epoch
                && lease.release.validate().is_ok()
                && lease.authorization_serial > 0
                && lease.authorization_epoch == self.keyboard_delivery.observed.approval_epoch
                && lease.authorization_serial <= self.physical_activity.snapshot().serial
                && self
                    .keyboard_delivery
                    .observed
                    .requests
                    .iter()
                    .any(|request| {
                        request.id == lease.request && request.available && request.focused
                    })
        });
        let ready = neutral
            || self
                .keyboard_delivery
                .lease
                .is_some_and(|old| accepted.is_some_and(|new| old.request == new.request));
        self.keyboard_delivery.pending = accepted.filter(|_| !ready);
        let accepted = accepted.filter(|_| ready);
        if accepted == self.keyboard_delivery.lease {
            return;
        }
        if self.keyboard_delivery.lease.is_some() {
            self.stop_keyboard_delivery(false, true);
        }
        let Some(accepted) =
            accepted.filter(|lease| lease.epoch == self.keyboard_delivery.observed.epoch)
        else {
            return;
        };
        self.keyboard_delivery.lease = Some(accepted);
        self.keyboard_delivery.observed.active = Some(accepted.request);
        if let Some(request) = self
            .keyboard_delivery
            .requests
            .iter()
            .find(|request| request.id == accepted.request)
        {
            request.object.active();
        }
        self.pending_client_events.push(DesktopEvent::StateChanged);
    }

    /// Revoke first, then balance delivery while the old surface can still hear.
    /// Remaining physical releases are swallowed until fresh presses begin.
    /// Raw XKB/source holds remain owned by actual aggregate input transitions.
    pub(super) fn stop_keyboard_delivery(&mut self, local_release: bool, announce: bool) {
        if self.keyboard_delivery.requests.is_empty()
            && self.keyboard_delivery.lease.is_none()
            && self.keyboard_delivery.pending.is_none()
        {
            // No capture context is being retired. Ordinary queued typing and
            // host workflows retain their existing generation-recovery route.
            return;
        }
        self.keyboard_delivery.pending = None;
        if local_release {
            self.keyboard_delivery.observed.approval_epoch = self
                .keyboard_delivery
                .observed
                .approval_epoch
                .saturating_add(1);
        }
        let Some(lease) = self.keyboard_delivery.lease.take() else {
            if local_release {
                self.keyboard_delivery.observed.epoch =
                    self.keyboard_delivery.observed.epoch.saturating_add(1);
                self.pending_client_events.push(DesktopEvent::StateChanged);
            }
            return;
        };
        if local_release {
            if let Some(request) = self
                .keyboard_delivery
                .observed
                .requests
                .iter()
                .find(|r| r.id == lease.request)
            {
                self.keyboard_delivery.observed.last_release = Some(KeyboardDeliveryRelease {
                    owner: request.owner,
                    activity_serial: self.physical_activity.snapshot().serial,
                });
            }
        }
        self.keyboard_delivery.observed.epoch =
            self.keyboard_delivery.observed.epoch.saturating_add(1);
        self.keyboard_delivery.observed.active = None;
        let surface = if let Some(request) = self
            .keyboard_delivery
            .requests
            .iter()
            .find(|r| r.id == lease.request)
        {
            if announce && request.surface.alive() {
                request.object.inactive();
            }
            Some(request.surface.clone())
        } else {
            None
        };
        let focused = surface.as_ref().is_some_and(|surface| {
            surface.alive()
                && self
                    .keyboard
                    .current_focus()
                    .is_some_and(|target| target.surface() == surface)
        });
        for code in std::mem::take(&mut self.keyboard_delivery.delivered) {
            if let Some(surface) = surface.as_ref().filter(|_| focused) {
                self.deliver_keyboard_key(
                    surface,
                    code,
                    KeyState::Released,
                    SERIAL_COUNTER.next_serial(),
                    0,
                );
            }
            self.keyboard.forget_forwarded_key(code);
            self.intercepted_keys.entry(code).or_insert(false);
        }
        if let Some(surface) = surface.as_ref().filter(|_| focused) {
            let mut modifiers = self.keyboard.modifier_state();
            modifiers.serialized.depressed = 0;
            modifiers.serialized.latched = 0;
            self.deliver_keyboard_modifiers(surface, modifiers, SERIAL_COUNTER.next_serial());
            // Balancing modifiers cleared client view without altering XKB; next admitted key must
            // re-sync.
            self.keyboard_delivery.modifiers_need_sync = true;
        }
        self.pending_client_events.push(DesktopEvent::StateChanged);
    }

    pub(super) fn revoke_delivery_request(&mut self, id: u64) {
        if self
            .keyboard_delivery
            .lease
            .is_some_and(|lease| lease.request == id)
        {
            self.stop_keyboard_delivery(true, true);
            return;
        }
        // A response can already have withdrawn the lease before its action
        // arrives. The explicit local revocation still fences this owner.
        if let Some(request) = self
            .keyboard_delivery
            .observed
            .requests
            .iter()
            .find(|request| request.id == id)
        {
            self.keyboard_delivery.observed.last_release = Some(KeyboardDeliveryRelease {
                owner: request.owner,
                activity_serial: self.physical_activity.snapshot().serial,
            });
        }
        self.stop_keyboard_delivery(true, true);
    }

    pub(super) fn note_delivery_key(&mut self, code: Keycode, state: KeyState) {
        if self.keyboard_delivery.lease.is_none() {
            return;
        }
        match state {
            KeyState::Pressed => {
                self.keyboard_delivery.delivered.insert(code);
            }
            KeyState::Released => {
                self.keyboard_delivery.delivered.remove(&code);
            }
        }
    }
}

impl GlobalDispatch<ZwpKeyboardShortcutsInhibitManagerV1, ()> for WaylandState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpKeyboardShortcutsInhibitManagerV1>,
        _: &(),
        data: &mut DataInit<'_, Self>,
    ) {
        data.init(resource, ());
    }
}
impl Dispatch<ZwpKeyboardShortcutsInhibitManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &ZwpKeyboardShortcutsInhibitManagerV1,
        request: zwp_keyboard_shortcuts_inhibit_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data: &mut DataInit<'_, Self>,
    ) {
        if let zwp_keyboard_shortcuts_inhibit_manager_v1::Request::InhibitShortcuts {
            id,
            surface,
            seat,
        } = request
        {
            let logical_seat = Seat::<Self>::from_resource(&seat);
            if state
                .keyboard_delivery
                .requests
                .iter()
                .any(|r| r.surface == surface && Some(&r.seat) == logical_seat.as_ref())
            {
                manager.post_error(
                    zwp_keyboard_shortcuts_inhibit_manager_v1::Error::AlreadyInhibited,
                    "this surface and seat already have an inhibitor",
                );
                return;
            }
            let Some(token) = state.allocate_delivery_id() else {
                data.init(id, 0u64);
                return;
            };
            let object = data.init(id, token);
            let Some(seat) = logical_seat else {
                return;
            };
            state.admit_delivery_request(
                DeliveryRequest {
                    id: token,
                    object: DeliveryObject::Native(object),
                    surface,
                    seat,
                },
                client,
            );
        }
    }
}
impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, u64> for WaylandState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        _: zwp_keyboard_shortcuts_inhibitor_v1::Request,
        _: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, _: &ZwpKeyboardShortcutsInhibitorV1, id: &u64) {
        state.forget_delivery_request(*id);
    }
}
impl GlobalDispatch<ZwpXwaylandKeyboardGrabManagerV1, ()> for WaylandState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpXwaylandKeyboardGrabManagerV1>,
        _: &(),
        data: &mut DataInit<'_, Self>,
    ) {
        data.init(resource, ());
    }
    fn can_view(client: Client, _: &()) -> bool {
        client.get_data::<XWaylandClientData>().is_some()
    }
}
impl Dispatch<ZwpXwaylandKeyboardGrabManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &ZwpXwaylandKeyboardGrabManagerV1,
        request: zwp_xwayland_keyboard_grab_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data: &mut DataInit<'_, Self>,
    ) {
        if let zwp_xwayland_keyboard_grab_manager_v1::Request::GrabKeyboard { id, surface, seat } =
            request
        {
            let Some(token) = state.allocate_delivery_id() else {
                data.init(id, 0u64);
                return;
            };
            let object = data.init(id, token);
            let Some(seat) = Seat::<Self>::from_resource(&seat) else {
                return;
            };
            state.admit_delivery_request(
                DeliveryRequest {
                    id: token,
                    object: DeliveryObject::Xwayland(object),
                    surface,
                    seat,
                },
                client,
            );
        }
    }
}
impl Dispatch<ZwpXwaylandKeyboardGrabV1, u64> for WaylandState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwpXwaylandKeyboardGrabV1,
        _: zwp_xwayland_keyboard_grab_v1::Request,
        _: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, _: &ZwpXwaylandKeyboardGrabV1, id: &u64) {
        state.forget_delivery_request(*id);
    }
}
