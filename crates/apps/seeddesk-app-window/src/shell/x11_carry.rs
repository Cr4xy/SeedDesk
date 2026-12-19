//! XDND negotiation and lifecycle; selection bytes use the shared clipboard.

use std::{
    error::Error,
    sync::Arc,
    time::{Duration, Instant},
};

use seeddesk_app_ui::x11::{
    x11rb::{
        connection::Connection,
        protocol::{xproto::*, Event},
        wrapper::ConnectionExt as _,
    },
    Atoms, DragSource, Selections, XCBConnection,
};

use super::{Application, DndAction, Drag, DragEnd, DropTaking, Shell, Shown, WindowId};

const DEADLINE: Duration = Duration::from_secs(10);

struct Target {
    window: u32,
    delivery: u32,
    version: u32,
}
struct Outgoing {
    origin: WindowId,
    window: u32,
    drag: Drag,
    types: Vec<u32>,
    icon: Option<Arc<seeddesk_app_ui::x11::Window>>,
    target: Option<Target>,
    position: (i16, i16),
    sent_position: (i16, i16),
    requested: DndAction,
    sent_action: DndAction,
    time: u32,
    awaiting: bool,
    accepted: DndAction,
    released: bool,
    dropped: bool,
    deadline: Option<Instant>,
}
struct Incoming {
    source: DragSource,
    window: WindowId,
    native: u32,
    version: u32,
    offered: Vec<String>,
    at: (f64, f64),
    action: DndAction,
    time: u32,
}

pub(super) struct Carry {
    connection: Arc<XCBConnection>,
    root: u32,
    atoms: Atoms,
    selections: Selections,
    asked: Option<(WindowId, Drag)>,
    outgoing: Option<Outgoing>,
    over: Option<Incoming>,
    dropping: Option<Incoming>,
    ended: Option<DragEnd>,
}

impl Carry {
    pub fn new(
        connection: Arc<XCBConnection>,
        screen: usize,
        atoms: Atoms,
        selections: Selections,
    ) -> Self {
        let root = connection.setup().roots[screen].root;
        Self {
            connection,
            root,
            atoms,
            selections,
            asked: None,
            outgoing: None,
            over: None,
            dropping: None,
            ended: None,
        }
    }

    pub fn carrying(&self) -> bool {
        self.asked.is_some() || self.outgoing.is_some()
    }

    pub fn ask(&mut self, window: WindowId, drag: Drag) -> bool {
        if self.carrying() || self.ended.is_some() || !offerable(&drag) {
            return false;
        }
        self.asked = Some((window, drag));
        true
    }

    fn message(&self, delivery: u32, window: u32, type_: u32, data: [u32; 5]) -> bool {
        let event = ClientMessageEvent::new(32, window, type_, data);
        // Ignore BadWindow on foreign XDND receivers disappearing mid-drag.
        let sent = self
            .connection
            .send_event(false, delivery, EventMask::NO_EVENT, event)
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_some();
        let _ = self.connection.flush();
        sent
    }

    fn action_atom(&self, action: DndAction) -> u32 {
        if action == DndAction::Copy {
            self.atoms.XdndActionCopy
        } else if action == DndAction::Move {
            self.atoms.XdndActionMove
        } else if action == DndAction::Ask {
            self.atoms.XdndActionAsk
        } else {
            0
        }
    }

    fn action(&self, atom: u32) -> DndAction {
        if atom == self.atoms.XdndActionCopy {
            DndAction::Copy
        } else if atom == self.atoms.XdndActionMove {
            DndAction::Move
        } else if atom == self.atoms.XdndActionAsk {
            DndAction::Ask
        } else {
            DndAction::empty()
        }
    }

    fn begin(
        &mut self,
        origin: WindowId,
        window: u32,
        drag: Drag,
        time: u32,
    ) -> Result<(), Box<dyn Error>> {
        let result = self.begin_inner(origin, window, drag, time);
        if result.is_err() {
            // Ownership can have succeeded before a later native request
            // refuses startup. No source may retain that abandoned payload.
            self.outgoing = None;
            self.selections.end_drag(time);
            let _ = self.connection.ungrab_pointer(time);
        }
        result
    }

    fn begin_inner(
        &mut self,
        origin: WindowId,
        window: u32,
        drag: Drag,
        time: u32,
    ) -> Result<(), Box<dyn Error>> {
        let types = drag
            .payloads
            .iter()
            .map(|(format, _)| {
                Ok(self
                    .connection
                    .intern_atom(false, format.as_bytes())?
                    .reply()?
                    .atom)
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        if !self
            .selections
            .own_shared_drag(window, &drag.payloads, time)
        {
            return Err("cannot own the X11 drag selection".into());
        }
        self.connection.change_property32(
            PropMode::REPLACE,
            window,
            self.atoms.XdndTypeList,
            AtomEnum::ATOM,
            &types,
        )?;
        let pointer = self.connection.query_pointer(self.root)?.reply()?;
        let grabbed = self
            .connection
            .grab_pointer(
                false,
                window,
                EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                0u32,
                0u32,
                time,
            )?
            .reply()?;
        if grabbed.status != GrabStatus::SUCCESS {
            self.selections.end_drag(time);
            return Err("cannot grab the X11 drag pointer".into());
        }
        let requested = requested(drag.actions, pointer.mask.into());
        self.outgoing = Some(Outgoing {
            origin,
            window,
            drag,
            types,
            icon: None,
            target: None,
            position: (pointer.root_x, pointer.root_y),
            sent_position: (pointer.root_x, pointer.root_y),
            requested,
            sent_action: requested,
            time,
            awaiting: false,
            accepted: DndAction::empty(),
            released: false,
            dropped: false,
            deadline: None,
        });
        self.motion(pointer.root_x, pointer.root_y, time, pointer.mask.into())?;
        Ok(())
    }

    fn target_at(&self) -> Option<Target> {
        let mut at = self.root;
        let mut ancestors = Vec::new();
        // Walk the pointer's actual window ancestry, including a window
        // manager's frame. An XDND-aware child takes precedence over its parent.
        for _ in 0..64 {
            let pointer = self.connection.query_pointer(at).ok()?.reply().ok()?;
            if pointer.child == 0 || pointer.child == at {
                break;
            }
            at = pointer.child;
            ancestors.push(at);
        }
        for window in ancestors.into_iter().rev() {
            let proxy = self
                .connection
                .get_property(false, window, self.atoms.XdndProxy, AtomEnum::WINDOW, 0, 1)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().and_then(|mut values| values.next()));
            let delivery = proxy
                .filter(|proxy| {
                    self.connection
                        .get_property(false, *proxy, self.atoms.XdndProxy, AtomEnum::WINDOW, 0, 1)
                        .ok()
                        .and_then(|cookie| cookie.reply().ok())
                        .is_some_and(|reply| {
                            reply.value32().and_then(|mut values| values.next()) == Some(*proxy)
                        })
                })
                .unwrap_or(window);
            let Some(reply) = self
                .connection
                .get_property(false, delivery, self.atoms.XdndAware, AtomEnum::ATOM, 0, 1)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
            else {
                continue;
            };
            let Some(version) = reply.value32().and_then(|mut values| values.next()) else {
                continue;
            };
            if version == 0 {
                continue;
            }
            return Some(Target {
                window,
                delivery,
                version: version.min(5),
            });
        }
        None
    }

    fn motion(&mut self, x: i16, y: i16, time: u32, modifiers: u16) -> Result<(), Box<dyn Error>> {
        let target = self.target_at();
        let Some(mut outgoing) = self.outgoing.take() else {
            return Ok(());
        };
        if outgoing.dropped || outgoing.released {
            self.outgoing = Some(outgoing);
            return Ok(());
        }
        outgoing.position = (x, y);
        outgoing.requested = requested(outgoing.drag.actions, modifiers);
        outgoing.time = time;
        if let Some(icon) = &outgoing.icon {
            icon.move_to(i32::from(x) + 12, i32::from(y) + 12);
        }
        if outgoing.target.as_ref().map(|target| target.window)
            != target.as_ref().map(|target| target.window)
        {
            if let Some(previous) = outgoing.target.take() {
                self.message(
                    previous.delivery,
                    previous.window,
                    self.atoms.XdndLeave,
                    [outgoing.window, 0, 0, 0, 0],
                );
            }
            outgoing.accepted = DndAction::empty();
            outgoing.awaiting = false;
            outgoing.target = target;
            if let Some(target) = &outgoing.target {
                let mut data = [
                    outgoing.window,
                    target.version << 24 | u32::from(outgoing.types.len() > 3),
                    0,
                    0,
                    0,
                ];
                for (slot, atom) in data[2..].iter_mut().zip(&outgoing.types) {
                    *slot = *atom;
                }
                if !self.message(target.delivery, target.window, self.atoms.XdndEnter, data) {
                    outgoing.target = None;
                }
            }
        }
        if !outgoing.awaiting {
            self.position(&mut outgoing);
        }
        self.outgoing = Some(outgoing);
        Ok(())
    }

    fn position(&self, outgoing: &mut Outgoing) {
        let Some(target) = &outgoing.target else {
            return;
        };
        let action = outgoing.requested;
        let (x, y) = outgoing.position;
        let point = u32::from(x as u16) << 16 | u32::from(y as u16);
        outgoing.awaiting = self.message(
            target.delivery,
            target.window,
            self.atoms.XdndPosition,
            [
                outgoing.window,
                0,
                point,
                outgoing.time,
                self.action_atom(action),
            ],
        );
        outgoing.sent_position = outgoing.position;
        outgoing.sent_action = outgoing.requested;
    }

    fn release(&mut self, now: Instant) {
        let Some(mut outgoing) = self.outgoing.take() else {
            return;
        };
        if outgoing.released {
            self.outgoing = Some(outgoing);
            return;
        }
        let _ = self.connection.ungrab_pointer(0u32);
        outgoing.icon = None;
        outgoing.released = true;
        outgoing.deadline = Some(now + DEADLINE);
        if !outgoing.awaiting {
            self.drop_on_target(&mut outgoing);
        }
        self.outgoing = Some(outgoing);
        let _ = self.connection.flush();
    }

    fn drop_on_target(&mut self, outgoing: &mut Outgoing) {
        if let Some(target) = &outgoing.target {
            if !outgoing.accepted.is_empty()
                && outgoing.drag.actions.contains(outgoing.accepted)
                && self.message(
                    target.delivery,
                    target.window,
                    self.atoms.XdndDrop,
                    [outgoing.window, 0, outgoing.time, 0, 0],
                )
            {
                outgoing.dropped = true;
                return;
            }
            self.message(
                target.delivery,
                target.window,
                self.atoms.XdndLeave,
                [outgoing.window, 0, 0, 0, 0],
            );
        }
        self.ended = Some(DragEnd::Cancelled);
    }

    pub fn cancel(&mut self) {
        self.asked = None;
        if let Some(outgoing) = self.outgoing.take() {
            if let Some(target) = outgoing.target {
                self.message(
                    target.delivery,
                    target.window,
                    self.atoms.XdndLeave,
                    [outgoing.window, 0, 0, 0, 0],
                );
            }
            let _ = self.connection.ungrab_pointer(0u32);
            self.selections.end_drag(0);
            self.ended = Some(DragEnd::Cancelled);
        }
    }

    pub fn modifiers(&mut self, mask: u16) {
        if let Some(mut outgoing) = self.outgoing.take() {
            if !outgoing.released {
                outgoing.requested = requested(outgoing.drag.actions, mask);
                if !outgoing.awaiting {
                    self.position(&mut outgoing);
                }
            }
            self.outgoing = Some(outgoing);
        }
    }

    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.outgoing
            .as_ref()?
            .deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    pub fn poll(&mut self, now: Instant) {
        if self
            .outgoing
            .as_ref()
            .is_some_and(|outgoing| outgoing.deadline.is_some_and(|deadline| now >= deadline))
        {
            self.cancel();
        }
    }

    fn take_drop(&mut self) -> Option<PendingDrop> {
        Some(PendingDrop {
            incoming: self.dropping.take()?,
            connection: self.connection.clone(),
            atoms: self.atoms,
            finished: false,
        })
    }
    fn finish(&mut self, arrived: bool) -> Option<WindowId> {
        let receipt = self.take_drop()?;
        let window = receipt.incoming.window;
        receipt.finish(arrived);
        Some(window)
    }
}

pub(super) struct PendingDrop {
    incoming: Incoming,
    connection: Arc<XCBConnection>,
    atoms: Atoms,
    finished: bool,
}
impl PendingDrop {
    pub(super) fn target(&self) -> (WindowId, DndAction) {
        (self.incoming.window, self.incoming.action)
    }
    pub(super) fn source(&self) -> u32 {
        self.incoming.source.window()
    }
    pub(super) fn finish(mut self, adopted: bool) {
        self.finished = true;
        self.reply(adopted);
    }
    fn reply(&self, adopted: bool) {
        let incoming = &self.incoming;
        let action = if incoming.action == DndAction::Move {
            self.atoms.XdndActionMove
        } else if incoming.action == DndAction::Copy {
            self.atoms.XdndActionCopy
        } else {
            0
        };
        let success = adopted && incoming.version >= 5 && action != 0;
        let event = ClientMessageEvent::new(
            32,
            incoming.source.window(),
            self.atoms.XdndFinished,
            [
                incoming.native,
                u32::from(success),
                if success { action } else { 0 },
                0,
                0,
            ],
        );
        let _ = self
            .connection
            .send_event(false, incoming.source.window(), EventMask::NO_EVENT, event)
            .ok()
            .and_then(|cookie| cookie.check().ok());
        let _ = self.connection.flush();
    }
}

impl Drop for PendingDrop {
    fn drop(&mut self) {
        if !self.finished {
            self.reply(false);
        }
    }
}

impl<A: Application> Shell<A> {
    pub(super) fn x11_carry_out(&mut self) {
        let asked = self
            .desk
            .x11
            .as_mut()
            .and_then(|wire| wire.drag.asked.take());
        if let Some((window, drag)) = asked {
            let icon_size = drag.icon;
            let native = self
                .desk
                .state(window)
                .and_then(|state| match &state.shown {
                    Shown::X11(surface) => Some(surface.window.id),
                    _ => None,
                });
            let time = self.desk.press_serial.unwrap_or(self.desk.serial);
            let result = native
                .ok_or_else(|| "the drag's window closed".to_owned())
                .and_then(|native| {
                    self.desk
                        .x11
                        .as_mut()
                        .expect("X11 desk")
                        .drag
                        .begin(window, native, drag, time)
                        .map_err(|error| error.to_string())
                });
            if let Err(error) = result {
                eprintln!("X11: {error}");
                self.app.drag_ended(&mut self.desk, DragEnd::Cancelled);
            } else if let Some((width, height)) = icon_size {
                let scale = self.desk.scale(window);
                let size = (
                    width.max(1).saturating_mul(scale),
                    height.max(1).saturating_mul(scale),
                );
                if let Some(layout) = super::FrameLayout::new(size) {
                    let wire = self.desk.x11.as_ref().expect("X11 desk");
                    if let Ok(icon) = seeddesk_app_ui::x11::Window::drag_icon(
                        wire.connection.clone(),
                        wire.screen,
                        &wire.atoms,
                        size,
                    ) {
                        let Some(mut pixels) =
                            super::draw::allocate_kept(false, layout.bytes, None)
                        else {
                            return;
                        };
                        self.app.paint_drag_icon(&mut super::Frame::new(
                            &mut pixels,
                            size,
                            scale,
                            crate::frames::Damage::Everything,
                            None,
                        ));
                        if icon.present(&pixels, size.0, size.1).is_ok() {
                            if let Some(outgoing) = self
                                .desk
                                .x11
                                .as_mut()
                                .expect("X11 desk")
                                .drag
                                .outgoing
                                .as_mut()
                            {
                                icon.move_to(
                                    i32::from(outgoing.position.0) + 12,
                                    i32::from(outgoing.position.1) + 12,
                                );
                                outgoing.icon = Some(icon);
                            }
                        }
                    }
                }
            }
        }
        let ended = self
            .desk
            .x11
            .as_mut()
            .and_then(|wire| wire.drag.ended.take());
        if let Some(ended) = ended {
            let wire = self.desk.x11.as_mut().expect("X11 desk");
            wire.drag.outgoing = None;
            wire.selections.end_drag(0);
            self.desk.press_serial = None;
            self.app.drag_ended(&mut self.desk, ended);
        }
    }

    pub(super) fn take_x11_drop(&mut self) -> Option<PendingDrop> {
        self.desk.x11.as_mut()?.drag.take_drop()
    }

    pub(super) fn finish_x11_drop(&mut self, arrived: bool) -> Option<WindowId> {
        self.desk.x11.as_mut()?.drag.finish(arrived)
    }

    pub(super) fn x11_drag_window_closed(&mut self, window: WindowId) {
        if let Some(wire) = &mut self.desk.x11 {
            if wire
                .drag
                .outgoing
                .as_ref()
                .is_some_and(|out| out.origin == window)
            {
                wire.drag.cancel();
            }
            if wire
                .drag
                .over
                .as_ref()
                .is_some_and(|over| over.window == window)
            {
                wire.drag.over = None;
            }
            if wire
                .drag
                .dropping
                .as_ref()
                .is_some_and(|drop| drop.window == window)
            {
                wire.drag.finish(false);
                self.desk.input.clipboard.cancel_x11_drop();
            }
        }
    }

    pub(super) fn x11_drag_event(&mut self, event: &Event) -> Result<bool, Box<dyn Error>> {
        match event {
            Event::DestroyNotify(event) => {
                self.desk.carry.x11_source_gone(event.window);
                if let Some(window) = self.x_window(event.window) {
                    self.desk.carry.cancel_completions(window);
                }
                return Ok(false);
            }
            Event::SelectionClear(event)
                if self.desk.x11.as_ref().is_some_and(|wire| {
                    event.selection == wire.atoms.XdndSelection
                        && wire
                            .drag
                            .outgoing
                            .as_ref()
                            .is_some_and(|outgoing| outgoing.window == event.owner)
                }) =>
            {
                let wire = self.desk.x11.as_mut().expect("X11 desk");
                if wire
                    .connection
                    .get_selection_owner(wire.atoms.XdndSelection)?
                    .reply()?
                    .owner
                    != event.owner
                {
                    wire.drag.cancel();
                }
                return Ok(true);
            }
            Event::MotionNotify(event)
                if self
                    .desk
                    .x11
                    .as_ref()
                    .is_some_and(|wire| wire.drag.outgoing.is_some()) =>
            {
                self.desk.x11.as_mut().expect("X11 desk").drag.motion(
                    event.root_x,
                    event.root_y,
                    event.time,
                    event.state.into(),
                )?;
                return Ok(true);
            }
            Event::ButtonRelease(event)
                if event.detail == 1
                    && self
                        .desk
                        .x11
                        .as_ref()
                        .is_some_and(|wire| wire.drag.outgoing.is_some()) =>
            {
                let now = self.desk.now();
                self.desk.x11.as_mut().expect("X11 desk").drag.release(now);
                return Ok(true);
            }
            Event::ClientMessage(event) if event.format == 32 => {
                let atoms = self.desk.x11.as_ref().expect("X11 desk").atoms;
                let data = event.data.as_data32();
                if event.type_ == atoms.XdndStatus || event.type_ == atoms.XdndFinished {
                    let drag = &mut self.desk.x11.as_mut().expect("X11 desk").drag;
                    let Some(mut outgoing) = drag.outgoing.take() else {
                        return Ok(true);
                    };
                    if outgoing.window == event.window
                        && outgoing
                            .target
                            .as_ref()
                            .is_some_and(|target| target.window == data[0])
                    {
                        if event.type_ == atoms.XdndStatus && outgoing.awaiting && !outgoing.dropped
                        {
                            let accepted = if data[1] & 1 != 0 {
                                drag.action(data[4])
                            } else {
                                DndAction::empty()
                            };
                            match outgoing.status(accepted) {
                                StatusNext::Position => drag.position(&mut outgoing),
                                StatusNext::Drop => drag.drop_on_target(&mut outgoing),
                                StatusNext::None => {}
                            }
                        } else if event.type_ == atoms.XdndFinished && outgoing.dropped {
                            drag.ended =
                                Some(outgoing.finished(data[1] & 1 != 0, drag.action(data[2])));
                        }
                    }
                    drag.outgoing = Some(outgoing);
                    return Ok(true);
                }
                let Some(window) = self.x_window(event.window) else {
                    return Ok(false);
                };
                if event.type_ == atoms.XdndEnter {
                    if data[0] == 0 || data[1] >> 24 == 0 {
                        return Ok(true);
                    }
                    // Watch source window destruction so a deferred drop cannot revive after its
                    // X11 source dies.
                    if let Some(wire) = &self.desk.x11 {
                        if let Some(attributes) = wire
                            .connection
                            .get_window_attributes(data[0])
                            .ok()
                            .and_then(|cookie| cookie.reply().ok())
                        {
                            let _ = wire
                                .connection
                                .change_window_attributes(
                                    data[0],
                                    &ChangeWindowAttributesAux::new().event_mask(
                                        attributes.your_event_mask | EventMask::STRUCTURE_NOTIFY,
                                    ),
                                )
                                .ok()
                                .and_then(|cookie| cookie.check().ok());
                        }
                    }
                    let wire = self.desk.x11.as_ref().expect("X11 desk");
                    let Some(source) = wire.drag.selections.drag_source(data[0]).ok().flatten()
                    else {
                        return Ok(true);
                    };
                    let types = if data[1] & 1 != 0 {
                        let Some(property) = wire
                            .connection
                            .get_property(false, data[0], atoms.XdndTypeList, AtomEnum::ATOM, 0, 64)
                            .ok()
                            .and_then(|cookie| cookie.reply().ok())
                        else {
                            return Ok(true);
                        };
                        if property.bytes_after != 0 {
                            return Ok(true);
                        }
                        property
                            .value32()
                            .map(|values| values.collect::<Vec<_>>())
                            .unwrap_or_default()
                    } else {
                        data[2..]
                            .iter()
                            .copied()
                            .filter(|atom| *atom != 0)
                            .collect()
                    };
                    let mut offered = Vec::new();
                    for atom in types {
                        if let Ok(reply) = wire.connection.get_atom_name(atom)?.reply() {
                            if reply.name.len() <= 256 {
                                if let Ok(name) = String::from_utf8(reply.name) {
                                    offered.push(name);
                                }
                            }
                        }
                    }
                    self.desk.x11.as_mut().expect("X11 desk").drag.over = Some(Incoming {
                        source,
                        window,
                        native: event.window,
                        version: (data[1] >> 24).min(5),
                        offered,
                        at: (0.0, 0.0),
                        action: DndAction::empty(),
                        time: 0,
                    });
                    return Ok(true);
                }
                if event.type_ == atoms.XdndPosition {
                    let Some(mut incoming) =
                        self.desk.x11.as_mut().expect("X11 desk").drag.over.take()
                    else {
                        return Ok(true);
                    };
                    if incoming.source.window() != data[0] || incoming.window != window {
                        self.desk.x11.as_mut().expect("X11 desk").drag.over = Some(incoming);
                        return Ok(true);
                    }
                    let wire = self.desk.x11.as_ref().expect("X11 desk");
                    let Some(point) = wire
                        .connection
                        .translate_coordinates(
                            wire.drag.root,
                            event.window,
                            (data[2] >> 16) as i16,
                            data[2] as i16,
                        )
                        .ok()
                        .and_then(|cookie| cookie.reply().ok())
                    else {
                        self.desk.close(window);
                        return Ok(true);
                    };
                    let scale = f64::from(self.desk.scale(window));
                    incoming.at = (
                        f64::from(point.dst_x) / scale,
                        f64::from(point.dst_y) / scale,
                    );
                    incoming.time = data[3];
                    let previous_action = incoming.action;
                    let requested = wire.drag.action(data[4]);
                    let wish = self.app.drag_over(
                        &mut self.desk,
                        window,
                        incoming.at.0,
                        incoming.at.1,
                        &incoming.offered,
                    );
                    incoming.action = negotiated(wish.as_ref(), &incoming.offered, requested);
                    if incoming.action != previous_action {
                        self.app
                            .drag_action(&mut self.desk, window, incoming.action);
                    }
                    let wire = self.desk.x11.as_mut().expect("X11 desk");
                    wire.drag.message(
                        incoming.source.window(),
                        incoming.source.window(),
                        atoms.XdndStatus,
                        [
                            incoming.native,
                            2 | u32::from(!incoming.action.is_empty()),
                            0,
                            0,
                            wire.drag.action_atom(incoming.action),
                        ],
                    );
                    wire.drag.over = Some(incoming);
                    self.desk.redraw(window);
                    return Ok(true);
                }
                if event.type_ == atoms.XdndLeave || event.type_ == atoms.XdndDrop {
                    let Some(incoming) = self.desk.x11.as_mut().expect("X11 desk").drag.over.take()
                    else {
                        return Ok(true);
                    };
                    if incoming.source.window() != data[0] || incoming.window != window {
                        self.desk.x11.as_mut().expect("X11 desk").drag.over = Some(incoming);
                        return Ok(true);
                    }
                    if event.type_ == atoms.XdndLeave {
                        if self.app.drag_left(&mut self.desk, window) {
                            self.desk.redraw(window);
                        }
                    } else {
                        let taking = if incoming.action.is_empty() {
                            DropTaking::Refused
                        } else {
                            self.app.drop_here(
                                &mut self.desk,
                                window,
                                incoming.at.0,
                                incoming.at.1,
                                &incoming.offered,
                                incoming.action,
                            )
                        };
                        self.desk.x11.as_mut().expect("X11 desk").drag.finish(false);
                        self.desk.input.clipboard.cancel_x11_drop();
                        let source = incoming.source;
                        // Older XDND senders omit Drop timestamp; reuse Position's time since
                        // CurrentTime can match a later drag.
                        let time = if data[2] == 0 { incoming.time } else { data[2] };
                        self.desk.x11.as_mut().expect("X11 desk").drag.dropping = Some(incoming);
                        match taking {
                            DropTaking::Read(want)
                                if self.desk.input.clipboard.read_x11_drop(source, want, time) => {}
                            DropTaking::Taken => {
                                self.finish_x11_drop(true);
                            }
                            _ => {
                                self.finish_x11_drop(false);
                            }
                        }
                    }
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StatusNext {
    None,
    Position,
    Drop,
}
impl Outgoing {
    fn status(&mut self, accepted: DndAction) -> StatusNext {
        self.awaiting = false;
        self.accepted = if !self.requested.is_empty() && self.drag.actions.contains(accepted) {
            accepted
        } else {
            DndAction::empty()
        };
        if self.sent_position != self.position || self.sent_action != self.requested {
            StatusNext::Position
        } else if self.released {
            StatusNext::Drop
        } else {
            StatusNext::None
        }
    }
    fn finished(&self, succeeded: bool, action: DndAction) -> DragEnd {
        if self
            .target
            .as_ref()
            .is_some_and(|target| target.version < 5)
        {
            DragEnd::Finished(self.accepted)
        } else if succeeded
            && !action.is_empty()
            && self.drag.actions.contains(action)
            && (action == self.accepted || self.accepted == DndAction::Ask)
        {
            DragEnd::Finished(action)
        } else {
            DragEnd::Cancelled
        }
    }
}
fn negotiated(
    wish: Option<&super::DropWish>,
    offered: &[String],
    requested: DndAction,
) -> DndAction {
    wish.filter(|wish| offered.contains(&wish.format))
        .map_or_else(DndAction::empty, |wish| {
            if !requested.is_empty() && wish.actions.contains(requested) {
                requested
            } else if !wish.preferred.is_empty() && wish.actions.contains(wish.preferred) {
                wish.preferred
            } else {
                DndAction::empty()
            }
        })
}

fn offerable(drag: &Drag) -> bool {
    !drag.payloads.is_empty()
        && drag.payloads.len() <= 64
        && !drag.actions.is_empty()
        && drag.payloads.iter().all(|(format, bytes)| {
            !format.is_empty()
                && format.len() <= 256
                && (drag.prepared || bytes.len() <= seeddesk_app_ui::clipboard::MAX_PICTURE_BYTES)
        })
}
#[cfg(test)]
#[path = "x11_carry_tests.rs"]
mod tests;

fn requested(actions: DndAction, modifiers: u16) -> DndAction {
    let preferred = if modifiers & 4 != 0 {
        DndAction::Copy
    } else if modifiers & 1 != 0 {
        DndAction::Move
    } else if actions.contains(DndAction::Copy) {
        DndAction::Copy
    } else if actions.contains(DndAction::Move) {
        DndAction::Move
    } else {
        DndAction::Ask
    };
    if actions.contains(preferred) {
        preferred
    } else {
        DndAction::empty()
    }
}
