//! A scoped drag offers data only to the explicitly addressed surface. Existing
//! single-seat clients may retain their original data device, so this exchange
//! routes those resources without borrowing the physical seat's drag state.
use super::*;
use smithay::reexports::wayland_server::protocol::wl_data_offer::{self, WlDataOffer};

pub(super) struct WindowDrag {
    epoch: u64,
    source: WlDataSource,
    mime_types: Vec<String>,
    actions: DndAction,
    target: Option<WlSurface>,
    devices: Vec<WlDataDevice>,
    transfer: Option<Arc<Mutex<DragTransfer>>>,
    dropped: bool,
    deadline: Instant,
}

struct DragTransfer {
    source: WlDataSource,
    mime_types: Vec<String>,
    actions: DndAction,
    accepted: Option<String>,
    action: DndAction,
    active: bool,
    dropped: bool,
    finished: bool,
    selected_offer: Option<smithay::reexports::wayland_server::backend::ObjectId>,
}

impl Drop for WindowDrag {
    fn drop(&mut self) {
        let finished = self.transfer.as_ref().is_some_and(|transfer| {
            let mut transfer = transfer.lock().expect("scoped drag transfer");
            transfer.active = false;
            transfer.finished
        });
        for device in &self.devices {
            device.leave();
        }
        if !finished && self.source.is_alive() {
            self.source.cancelled();
        }
    }
}

struct DragOffer {
    negotiation: Mutex<DndAction>,
    session: String,
    epoch: u64,
    target: WlSurface,
    transfer: Arc<Mutex<DragTransfer>>,
}

impl WaylandState {
    pub(in crate::compositor) fn start_window_drag(
        &mut self,
        client: &Client,
        source: &WlDataSource,
        origin: &WlSurface,
        serial: Serial,
    ) -> bool {
        let Some(index) = self.window_sessions.iter().position(|session| {
            !session.input_held()
                && session.devices.iter().any(|device| {
                    device.enabled
                        && &device.client == client
                        && device.pointer.has_grab(serial)
                        && device.pointer.grab_start_data().is_some_and(|start| {
                            start.focus.is_some_and(|(surface, _)| {
                                root_surface(&surface) == root_surface(origin)
                                    && self.family_draws(session, &surface)
                            })
                        })
                })
        }) else {
            return false;
        };
        if self.data_source_use(source).is_some() {
            source.post_error(
                wl_data_source::Error::InvalidSource,
                "data source was already used for a selection or drag",
            );
            return true;
        }
        let Ok(metadata) = with_source_metadata(source, |metadata| metadata.clone()) else {
            return false;
        };
        if !within_private_transfer_limits(&metadata.mime_types) {
            cancel_refused_data_source(source);
            return true;
        }
        let mut session = self.window_sessions.remove(index);
        session.drag = Some(WindowDrag {
            epoch: session.epoch,
            source: source.clone(),
            mime_types: metadata.mime_types,
            actions: metadata.dnd_action,
            target: None,
            devices: Vec::new(),
            transfer: None,
            dropped: false,
            deadline: crate::clock::behaviour() + Duration::from_secs(60),
        });
        let pointer = session.devices[0].pointer.clone();
        pointer.unset_grab(self, serial, input_time());
        pointer.motion(
            self,
            None,
            &SeatMotionEvent {
                serial,
                time: input_time(),
                location: pointer.current_location(),
            },
        );
        pointer.frame(self);
        self.window_sessions.insert(index, session);
        true
    }

    pub(super) fn move_window_drag(
        &mut self,
        session: &mut WindowSession,
        focus: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
        point: crate::model::Point,
    ) {
        let Some(drag) = &mut session.drag else {
            return;
        };
        if drag.dropped {
            return;
        }
        let next = focus.as_ref().map(|(surface, _)| surface.clone());
        if drag.target != next {
            if let Some(old) = drag.transfer.take() {
                old.lock().expect("scoped drag transfer").active = false;
            }
            for device in std::mem::take(&mut drag.devices) {
                device.leave();
            }
            drag.target = next;
            if let Some((surface, origin)) = &focus {
                if let Some(client) = surface.client() {
                    let transfer = Arc::new(Mutex::new(DragTransfer {
                        source: drag.source.clone(),
                        mime_types: drag.mime_types.clone(),
                        actions: drag.actions,
                        accepted: None,
                        action: DndAction::None,
                        active: true,
                        dropped: false,
                        finished: false,
                        selected_offer: None,
                    }));
                    for device in self.window_data_devices(&client) {
                        if let Ok(offer) = client.create_resource::<WlDataOffer, _, Self>(
                            &self.display_handle,
                            device.version(),
                            DragOffer {
                                negotiation: Mutex::new(if device.version() < 3 {
                                    DndAction::Copy
                                } else {
                                    DndAction::None
                                }),
                                session: session.id.clone(),
                                epoch: session.epoch,
                                target: surface.clone(),
                                transfer: Arc::clone(&transfer),
                            },
                        ) {
                            device.data_offer(&offer);
                            for mime in &drag.mime_types {
                                offer.offer(mime.clone());
                            }
                            if offer.version() >= 3 {
                                offer.source_actions(drag.actions);
                            }
                            device.enter(
                                SERIAL_COUNTER.next_serial().into(),
                                surface,
                                point.x - origin.x,
                                point.y - origin.y,
                                Some(&offer),
                            );
                            drag.devices.push(device);
                        }
                    }
                    drag.transfer = Some(transfer);
                }
            }
        } else if let Some((_, origin)) = &focus {
            for device in &drag.devices {
                device.motion(input_time(), point.x - origin.x, point.y - origin.y);
            }
        }
    }

    pub(super) fn drop_window_drag(&mut self, session: &mut WindowSession) {
        let accepted = session.drag.as_ref().is_some_and(|drag| {
            drag.transfer.as_ref().is_some_and(|transfer| {
                let transfer = transfer.lock().expect("scoped drag transfer");
                transfer.active && transfer.accepted.is_some() && !transfer.action.is_empty()
            })
        });
        if !accepted {
            session.drag = None;
            return;
        }
        let drag = session.drag.as_mut().expect("accepted scoped drag");
        for device in &drag.devices {
            device.drop();
        }
        drag.dropped = true;
        drag.deadline = crate::clock::behaviour() + Duration::from_secs(30);
        if let Some(transfer) = &drag.transfer {
            transfer.lock().expect("scoped drag transfer").dropped = true;
        }
        if drag.source.version() >= 3 {
            drag.source.dnd_drop_performed();
        }
    }

    pub(super) fn maintain_window_drag(&self, session: &mut WindowSession) {
        if session.drag.as_ref().is_some_and(|drag| {
            drag.epoch != session.epoch
                || !drag.source.is_alive()
                || crate::clock::behaviour() >= drag.deadline
                || drag
                    .transfer
                    .as_ref()
                    .is_some_and(|transfer| transfer.lock().expect("scoped drag transfer").finished)
        }) {
            session.drag = None;
        }
    }
}

impl Dispatch<WlDataOffer, DragOffer> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        offer: &WlDataOffer,
        request: wl_data_offer::Request,
        data: &DragOffer,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !state.window_sessions.iter().any(|session| {
            session.id == data.session
                && session.epoch == data.epoch
                && !session.input_held()
                && state.family_draws(session, &data.target)
                && data.target.client().is_some_and(|target| &target == client)
        }) {
            return;
        }
        let mut transfer = data.transfer.lock().expect("scoped drag transfer");
        if !transfer.active || !transfer.source.is_alive() {
            return;
        }
        match request {
            wl_data_offer::Request::Accept { mime_type, .. } => {
                if mime_type.is_none()
                    && transfer
                        .selected_offer
                        .as_ref()
                        .is_some_and(|id| id != &offer.id())
                {
                    return;
                }
                transfer.selected_offer = Some(offer.id());
                transfer.accepted = mime_type.filter(|mime| transfer.mime_types.contains(mime));
                transfer.source.target(transfer.accepted.clone());
                transfer.action = *data.negotiation.lock().expect("offer negotiation");
                if transfer.source.version() >= 3 {
                    transfer.source.action(transfer.action);
                }
            }
            wl_data_offer::Request::SetActions {
                dnd_actions,
                preferred_action,
            } => {
                let possible =
                    transfer.actions & dnd_actions.into_result().unwrap_or(DndAction::None);
                let preferred = preferred_action.into_result().unwrap_or(DndAction::None);
                let action = [preferred, DndAction::Copy, DndAction::Move, DndAction::Ask]
                    .into_iter()
                    .find(|action| {
                        [DndAction::Copy, DndAction::Move, DndAction::Ask].contains(action)
                            && possible.contains(*action)
                    })
                    .unwrap_or(DndAction::None);
                *data.negotiation.lock().expect("offer negotiation") = action;
                offer.action(action);
                if transfer
                    .selected_offer
                    .as_ref()
                    .is_some_and(|id| id != &offer.id())
                {
                    return;
                }
                transfer.selected_offer = Some(offer.id());
                transfer.action = action;
                if transfer.source.version() >= 3 {
                    transfer.source.action(action);
                }
            }
            wl_data_offer::Request::Receive { mime_type, fd } => {
                if transfer.mime_types.contains(&mime_type) {
                    transfer.source.send(mime_type, fd.as_fd());
                }
            }
            wl_data_offer::Request::Finish => {
                if transfer.selected_offer.as_ref() != Some(&offer.id()) {
                    return;
                }
                if transfer.dropped && transfer.accepted.is_some() && !transfer.action.is_empty() {
                    transfer.finished = true;
                    transfer.active = false;
                    if transfer.source.version() >= 3 {
                        transfer.source.dnd_finished();
                    }
                }
            }
            wl_data_offer::Request::Destroy
                if offer.version() < 3
                    && transfer.dropped
                    && transfer.accepted.is_some()
                    && transfer.action == DndAction::Copy
                    && transfer.selected_offer.as_ref() == Some(&offer.id()) =>
            {
                transfer.finished = true;
                transfer.active = false;
                if transfer.source.version() >= 3 {
                    transfer.source.dnd_finished();
                }
            }
            _ => {}
        }
    }
}
