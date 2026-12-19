use std::{
    cell::{Cell, RefCell},
    fmt,
    os::unix::io::OwnedFd,
    sync::{Arc, Mutex},
};

use wayland_server::{
    backend::{protocol::Message, ClientId, Handle, ObjectData, ObjectId},
    protocol::{
        wl_data_device_manager::DndAction,
        wl_data_offer::{self, WlDataOffer},
        wl_seat::WlSeat,
        wl_surface::WlSurface,
    },
    DisplayHandle, Resource,
};

use crate::utils::{Logical, Point, Serial, SERIAL_COUNTER};
use crate::wayland::seat::WaylandFocus;
use crate::{
    input::{
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
            PointerInnerHandle, RelativeMotionEvent,
        },
        touch::{GrabStartData as TouchGrabStartData, TouchGrab},
        Seat, SeatHandler,
    },
    wayland::selection::seat_data::SeatData,
};

use super::{DataDeviceHandler, DataDeviceUserData, DndReceiveOffer, ServerDndGrabHandler, SourceMetadata};

/// Grab during a compositor-initiated DnD operation.
pub struct ServerDnDGrab<D: ServerDndGrabHandler> {
    cancelled: Cell<bool>,
    forward_pointer: bool,
    dh: DisplayHandle,
    pointer_start_data: Option<PointerGrabStartData<D>>,
    touch_start_data: Option<TouchGrabStartData<D>>,
    metadata: super::SourceMetadata,
    context: D::Context,
    current_focus: Option<WlSurface>,
    pending_offers: Vec<wl_data_offer::WlDataOffer>,
    offer_data: Option<Arc<Mutex<ServerDndOfferData>>>,
    seat: Seat<D>,
}

impl<D: ServerDndGrabHandler + 'static> fmt::Debug for ServerDnDGrab<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerDnDGrab")
            .field("dh", &self.dh)
            .field("pointer_start_data", &self.pointer_start_data)
            .field("touch_start_data", &self.touch_start_data)
            .field("metadata", &self.metadata)
            .field("current_focus", &self.current_focus)
            .field("pending_offers", &self.pending_offers)
            .field("offer_data", &self.offer_data)
            .field("seat", &self.seat)
            .finish()
    }
}

impl<D: ServerDndGrabHandler> ServerDnDGrab<D> {
    /// Construct a resource-owned pointer drag for a compositor relay.
    pub fn new_pointer(
        dh: &DisplayHandle,
        start_data: PointerGrabStartData<D>,
        metadata: super::SourceMetadata,
        seat: Seat<D>,
        context: D::Context,
    ) -> Self {
        Self {
            cancelled: Cell::new(false),
            forward_pointer: false,
            dh: dh.clone(),
            pointer_start_data: Some(start_data),
            touch_start_data: None,
            metadata,
            context,
            current_focus: None,
            pending_offers: Vec::with_capacity(1),
            offer_data: None,
            seat,
        }
    }

    /// Keep delivering actual pointer events to the original implicit-grab
    /// client while separately routing the drag. Protocol translators need the
    /// physical release in their source protocol; this fabricates no input.
    pub fn with_forwarded_pointer(mut self) -> Self {
        self.forward_pointer = true;
        self
    }

    /// The resource-owned context of this grab, independent of newer drags.
    pub fn context(&self) -> &D::Context {
        &self.context
    }

    pub(crate) fn new_touch(
        dh: &DisplayHandle,
        start_data: TouchGrabStartData<D>,
        metadata: super::SourceMetadata,
        seat: Seat<D>,
        context: D::Context,
    ) -> Self {
        Self {
            cancelled: Cell::new(false),
            forward_pointer: false,
            dh: dh.clone(),
            pointer_start_data: None,
            touch_start_data: Some(start_data),
            metadata,
            context,
            current_focus: None,
            pending_offers: Vec::with_capacity(1),
            offer_data: None,
            seat,
        }
    }
}

impl<D> ServerDnDGrab<D>
where
    D: DataDeviceHandler,
    D: SeatHandler,
    D: 'static,
{
    // Keep the grab until the real release: cancellation must never invent a
    // physical release or send the eventual release to a different client.
    // Ordinary unset dispatches Drop, so explicit cancellation invalidates it.
    // An upstream report would make sense.
    pub(super) fn cancel_transfer(&self) -> bool {
        if self.cancelled.replace(true) {
            return false;
        }
        if let Some(offer) = &self.offer_data {
            offer.lock().unwrap().active = false;
        }
        if let Some(surface) = &self.current_focus {
            let seat_data = self
                .seat
                .user_data()
                .get::<RefCell<SeatData<D::SelectionUserData>>>()
                .unwrap()
                .borrow();
            for device in seat_data.known_data_devices() {
                if device.id().same_client_as(&surface.id()) {
                    device.leave();
                }
            }
        }
        true
    }

    pub(super) fn cancellation_context(&self) -> D::Context {
        self.context.clone()
    }

    fn update_focus<F: WaylandFocus>(
        &mut self,
        focus: Option<(F, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
        serial: Serial,
        time: u32,
    ) {
        if self.cancelled.get() {
            return;
        }
        let seat_data = self
            .seat
            .user_data()
            .get::<RefCell<SeatData<D::SelectionUserData>>>()
            .unwrap()
            .borrow_mut();
        if focus.as_ref().and_then(|(s, _)| s.wl_surface()).as_deref() != self.current_focus.as_ref() {
            // focus changed, we need to make a leave if appropriate
            if let Some(surface) = self.current_focus.take() {
                for device in seat_data.known_data_devices() {
                    if device.id().same_client_as(&surface.id()) {
                        device.leave();
                    }
                }
                // disable the offers
                self.pending_offers.clear();
                if let Some(offer_data) = self.offer_data.take() {
                    offer_data.lock().unwrap().active = false;
                }
            }
        }
        if let Some((surface, surface_location)) = focus
            .as_ref()
            .and_then(|(h, loc)| h.wl_surface().map(|s| (s, loc)))
        {
            // early return if the surface is no longer valid
            let client = match self.dh.get_client(surface.id()) {
                Ok(c) => c,
                _ => return,
            };
            let (x, y) = (location - *surface_location).into();
            if self.current_focus.is_none() {
                // We entered a new surface, send the data offer
                let offer_data = Arc::new(Mutex::new(ServerDndOfferData {
                    active: true,
                    dropped: false,
                    accepted: true,
                    chosen_action: DndAction::empty(),
                    selected_offer: None,
                    selected_legacy: false,
                }));
                for device in seat_data
                    .known_data_devices()
                    .filter(|d| d.id().same_client_as(&surface.id()))
                {
                    let handle = self.dh.backend_handle();
                    let wl_seat = match device.data::<DataDeviceUserData>() {
                        Some(data) => data.wl_seat.clone(),
                        None => continue,
                    };
                    // create a data offer
                    let offer = handle
                        .create_object::<D>(
                            client.id(),
                            WlDataOffer::interface(),
                            device.version(),
                            Arc::new(ServerDndData {
                                negotiation: Mutex::new(if device.version() < 3 {
                                    DndAction::Copy
                                } else {
                                    DndAction::None
                                }),
                                metadata: self.metadata.clone(),
                                context: self.context.clone(),
                                offer_data: offer_data.clone(),
                                wl_seat,
                                target: surface.as_ref().clone(),
                            }),
                        )
                        .unwrap();
                    let offer = WlDataOffer::from_id(&self.dh, offer).unwrap();
                    if offer.version() < 3 {
                        let mut data = offer_data.lock().unwrap();
                        if data.selected_offer.is_none() {
                            data.selected_offer = Some(offer.id());
                            data.selected_legacy = true;
                            data.chosen_action = DndAction::Copy;
                        }
                    }

                    // advertize the offer to the client
                    device.data_offer(&offer);
                    for mime_type in self.metadata.mime_types.iter().cloned() {
                        offer.offer(mime_type);
                    }
                    if offer.version() >= 3 {
                        offer.source_actions(self.metadata.dnd_action);
                    }
                    device.enter(serial.into(), &surface, x, y, Some(&offer));
                    self.pending_offers.push(offer);
                }
                self.offer_data = Some(offer_data);
                self.current_focus = Some(surface.into_owned());
            } else {
                // make a move
                for device in seat_data.known_data_devices() {
                    if device.id().same_client_as(&surface.id()) {
                        device.motion(time, x, y);
                    }
                }
            }
        }
    }

    fn drop(&mut self, data: &mut D) {
        if self.cancelled.get() {
            return;
        }
        // the user dropped, proceed to the drop
        let seat_data = self
            .seat
            .user_data()
            .get::<RefCell<SeatData<D::SelectionUserData>>>()
            .unwrap()
            .borrow_mut();
        let validated = if let Some(ref data) = self.offer_data {
            let data = data.lock().unwrap();
            (data.selected_legacy || data.accepted) && (!data.chosen_action.is_empty())
        } else {
            false
        };
        if let Some(ref surface) = self.current_focus {
            for device in seat_data.known_data_devices() {
                if device.id().same_client_as(&surface.id()) && validated {
                    device.drop();
                }
            }
        }
        if let Some(ref offer_data) = self.offer_data {
            let mut data = offer_data.lock().unwrap();
            if validated {
                data.dropped = true;
            } else {
                data.active = false;
            }
        }

        ServerDndGrabHandler::dropped(
            data,
            self.current_focus.clone(),
            validated,
            self.seat.clone(),
            &self.context,
        );
        if !validated {
            data.cancelled(self.seat.clone(), &self.context);
        }
        // in all cases abandon the drop
        // no more buttons are pressed, release the grab
        if let Some(ref surface) = self.current_focus {
            for device in seat_data.known_data_devices() {
                if device.id().same_client_as(&surface.id()) {
                    device.leave();
                }
            }
        }
    }
}

impl<D> PointerGrab<D> for ServerDnDGrab<D>
where
    D: DataDeviceHandler,
    D: SeatHandler,
    <D as SeatHandler>::PointerFocus: WaylandFocus,
    D: 'static,
{
    fn motion(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        focus: Option<(<D as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        let location = event.location;
        let serial = event.serial;
        let time = event.time;

        let source_focus = if self.forward_pointer {
            self.pointer_start_data
                .as_ref()
                .and_then(|start| start.focus.clone())
        } else {
            None
        };
        handle.motion(data, source_focus, event);

        self.update_focus(focus, location, serial, time);
    }

    fn relative_motion(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        focus: Option<(<D as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        let focus = if self.forward_pointer {
            self.pointer_start_data
                .as_ref()
                .and_then(|start| start.focus.clone())
        } else {
            focus
        };
        handle.relative_motion(data, focus, event);
    }

    fn button(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>, event: &ButtonEvent) {
        let serial = event.serial;
        let time = event.time;

        if self.forward_pointer {
            handle.button(data, event);
        }
        if handle.current_pressed().is_empty() {
            // the user dropped, proceed to the drop
            handle.unset_grab(self, data, serial, time, true);
        }
    }

    fn axis(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>, details: AxisFrame) {
        // we just forward the axis events as is
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut D,
        handle: &mut PointerInnerHandle<'_, D>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<D> {
        self.pointer_start_data.as_ref().unwrap()
    }

    fn unset(&mut self, data: &mut D) {
        self.drop(data);
    }
}

impl<D> TouchGrab<D> for ServerDnDGrab<D>
where
    D: DataDeviceHandler,
    D: SeatHandler,
    <D as SeatHandler>::TouchFocus: WaylandFocus,
    D: 'static,
{
    fn down(
        &mut self,
        _data: &mut D,
        _handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        _focus: Option<(<D as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        _event: &crate::input::touch::DownEvent,
        _seq: Serial,
    ) {
        // Ignore
    }

    fn up(
        &mut self,
        data: &mut D,
        handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        event: &crate::input::touch::UpEvent,
        _seq: Serial,
    ) {
        if event.slot != self.start_data().slot {
            return;
        }

        // the user dropped, proceed to the drop
        handle.unset_grab(self, data);
    }

    fn motion(
        &mut self,
        _data: &mut D,
        _handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        focus: Option<(<D as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &crate::input::touch::MotionEvent,
        _seq: Serial,
    ) {
        if event.slot != self.start_data().slot {
            return;
        }

        let location = event.location;
        let time = event.time;

        self.update_focus(focus, location, SERIAL_COUNTER.next_serial(), time);
    }

    fn frame(
        &mut self,
        _data: &mut D,
        _handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        _seq: Serial,
    ) {
    }

    fn cancel(
        &mut self,
        data: &mut D,
        handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        _seq: Serial,
    ) {
        if self.cancel_transfer() {
            data.cancelled(self.seat.clone(), &self.context);
        }
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        _data: &mut D,
        _handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        _event: &crate::input::touch::ShapeEvent,
        _seq: Serial,
    ) {
    }

    fn orientation(
        &mut self,
        _data: &mut D,
        _handle: &mut crate::input::touch::TouchInnerHandle<'_, D>,
        _event: &crate::input::touch::OrientationEvent,
        _seq: Serial,
    ) {
    }

    fn start_data(&self) -> &TouchGrabStartData<D> {
        self.touch_start_data.as_ref().unwrap()
    }

    fn unset(&mut self, data: &mut D) {
        self.drop(data);
    }
}

#[derive(Debug)]
struct ServerDndOfferData {
    active: bool,
    dropped: bool,
    accepted: bool,
    chosen_action: DndAction,
    selected_offer: Option<ObjectId>,
    selected_legacy: bool,
}

struct ServerDndData<C> {
    context: C,
    negotiation: Mutex<DndAction>,
    metadata: SourceMetadata,
    offer_data: Arc<Mutex<ServerDndOfferData>>,
    wl_seat: WlSeat,
    target: WlSurface,
}

impl<D> ObjectData<D> for ServerDndData<D::Context>
where
    D: DataDeviceHandler + SeatHandler + 'static,
{
    fn request(
        self: Arc<Self>,
        dh: &Handle,
        handler: &mut D,
        _client_id: ClientId,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData<D>>> {
        let dh = DisplayHandle::from(dh.clone());
        if let Ok((resource, request)) = WlDataOffer::parse_request(&dh, msg) {
            handle_server_dnd(handler, &resource, request, &self);
        }

        None
    }

    fn destroyed(
        self: Arc<Self>,
        _handle: &Handle,
        handler: &mut D,
        _client_id: ClientId,
        object_id: ObjectId,
    ) {
        let mut data = self.offer_data.lock().unwrap();
        if data.active && data.dropped && data.selected_offer.as_ref() == Some(&object_id) {
            data.active = false;
            let legacy = data.selected_legacy;
            drop(data);
            if let Some(seat) = Seat::<D>::from_resource(&self.wl_seat) {
                if legacy {
                    handler.finished(seat, &self.context);
                } else {
                    handler.cancelled(seat, &self.context);
                }
            }
        }
    }
}

fn handle_server_dnd<D>(
    handler: &mut D,
    offer: &WlDataOffer,
    request: wl_data_offer::Request,
    data: &ServerDndData<D::Context>,
) where
    D: DataDeviceHandler + SeatHandler + 'static,
{
    use self::wl_data_offer::Request;

    let context = &data.context;
    let negotiation = &data.negotiation;
    let metadata = &data.metadata;
    let offer_data = &data.offer_data;
    let wl_seat = &data.wl_seat;
    let target = &data.target;

    if !wl_seat.is_alive() {
        return;
    }
    let seat = match Seat::<D>::from_resource(wl_seat) {
        Some(s) => s,
        None => return,
    };

    let mut data = offer_data.lock().unwrap();
    match request {
        Request::Accept { mime_type, .. } => {
            if !data.active {
                return;
            }
            // An unused sibling offer cannot overwrite the selected transfer.
            if mime_type.is_none() && data.selected_offer.as_ref().is_some_and(|id| id != &offer.id()) {
                return;
            }
            let chosen_action = *negotiation.lock().unwrap();
            // Accept repeats with every motion: report only a change of the
            // selected offer or of its action.
            let changed = data.selected_offer.as_ref() != Some(&offer.id()) || data.chosen_action != chosen_action;
            data.selected_offer = Some(offer.id());
            data.selected_legacy = offer.version() < 3;
            data.chosen_action = chosen_action;
            if let Some(mtype) = &mime_type {
                data.accepted = metadata.mime_types.contains(mtype);
            } else {
                data.accepted = false;
            }
            // The handler may inspect the offer: never call it locked.
            drop(data);
            if changed {
                handler.action(chosen_action, seat.clone(), context);
            }
            handler.accept(mime_type, seat, context)
        }
        Request::Receive { mime_type, fd } => {
            // check if the source and associated mime type is still valid
            if metadata.mime_types.contains(&mime_type) && data.active {
                let state = Arc::clone(offer_data);
                let dropped_state = Arc::clone(offer_data);
                let identity = offer.id();
                let pin = DndReceiveOffer::new(
                    offer.clone(),
                    target.clone(),
                    move || {
                        let state = state.lock().unwrap();
                        state.active
                            && state.accepted
                            && !state.chosen_action.is_empty()
                            && state.selected_offer.as_ref() == Some(&identity)
                    },
                    move || dropped_state.lock().unwrap().dropped,
                );
                drop(data);
                ServerDndGrabHandler::receive(handler, pin, mime_type, fd, seat, context);
            }
        }
        Request::Destroy => {
            if data.active && data.dropped && data.selected_offer.as_ref() == Some(&offer.id()) {
                data.active = false;
                // Modern recipients attest success with Finish. Destroying
                // their exact dropped offer is refusal, while legacy offers
                // retain their established destroy-as-finish convention.
                let legacy = data.selected_legacy;
                drop(data);
                if legacy {
                    handler.finished(seat, context);
                } else {
                    handler.cancelled(seat, context);
                }
            }
        }
        Request::Finish => {
            // A sibling of the selected offer cannot finish it. An offer
            // nobody selected is refused below as not accepted.
            if data.selected_offer.as_ref().is_some_and(|id| id != &offer.id()) {
                return;
            }
            if !data.active {
                offer.post_error(
                    wl_data_offer::Error::InvalidFinish as u32,
                    "Cannot finish a data offer that is no longer active.",
                );
                return;
            }
            if !data.accepted {
                offer.post_error(
                    wl_data_offer::Error::InvalidFinish,
                    "Cannot finish a data offer that has not been accepted.",
                );
                return;
            }
            if !data.dropped {
                offer.post_error(
                    wl_data_offer::Error::InvalidFinish,
                    "Cannot finish a data offer that has not been dropped.",
                );
                return;
            }
            if data.chosen_action.is_empty() {
                offer.post_error(
                    wl_data_offer::Error::InvalidFinish,
                    "Cannot finish a data offer with no valid action.",
                );
                return;
            }

            data.active = false;
            drop(data);
            handler.finished(seat, context);
        }
        Request::SetActions {
            dnd_actions,
            preferred_action,
        } => {
            let dnd_actions = dnd_actions.into_result().unwrap_or(DndAction::None);
            let preferred_action = preferred_action.into_result().unwrap_or(DndAction::None);

            // preferred_action must only contain one bitflag at the same time
            if ![DndAction::None, DndAction::Move, DndAction::Copy, DndAction::Ask]
                .contains(&preferred_action)
            {
                offer.post_error(wl_data_offer::Error::InvalidAction, "Invalid preferred action.");
                return;
            }
            if !data.active {
                return;
            }
            let possible_actions = metadata.dnd_action & dnd_actions;
            // The handler chooses with the offer unlocked, and may have
            // retired it meanwhile.
            drop(data);
            let chosen_action = handler.action_choice(possible_actions, preferred_action);
            let mut data = offer_data.lock().unwrap();
            if !data.active {
                return;
            }
            // check that the user provided callback respects that one precise action should be chosen
            debug_assert!(
                [DndAction::None, DndAction::Move, DndAction::Copy, DndAction::Ask].contains(&chosen_action),
                "Only one precise action should be chosen"
            );
            *negotiation.lock().unwrap() = chosen_action;
            if offer.version() >= 3 {
                offer.action(chosen_action);
            }
            if data.selected_offer.as_ref().is_some_and(|id| id != &offer.id()) {
                return;
            }
            let changed = data.selected_offer.as_ref() != Some(&offer.id()) || data.chosen_action != chosen_action;
            data.selected_offer = Some(offer.id());
            data.selected_legacy = false;
            data.chosen_action = chosen_action;
            drop(data);
            if changed {
                handler.action(chosen_action, seat, context);
            }
        }
        _ => unreachable!(),
    }
}
