//! Touch is routed to its down surface, including cancellation after focus loss.
use super::{Application, PointerEvent, Shell, WindowId};
use seeddesk_app_ui::contact::Pointer;
pub use seeddesk_app_ui::contact::Touch;
use smithay_client_toolkit::reexports::client::{
    protocol::wl_touch::{self, WlTouch},
    Connection, Dispatch, Proxy, QueueHandle,
};

impl<A: Application> Shell<A> {
    pub(super) fn touch_arrived(&mut self, window: Option<WindowId>, event: Touch) {
        let target = match event {
            Touch::Down { .. } => window,
            Touch::Motion { id, .. }
            | Touch::Up { id, .. }
            | Touch::Shape { id, .. }
            | Touch::Orientation { id, .. } => self
                .desk
                .touches
                .get(id)
                .map(|contact| contact.target)
                .or_else(|| self.queued_touch_window(id)),
            Touch::Frame | Touch::Cancel => {
                let mut targets: std::collections::BTreeSet<_> =
                    self.desk.touches.targets().into_iter().collect();
                targets.extend(self.queued_touch_windows());
                targets.extend(self.desk.touch_frames.iter().copied());
                for target in targets {
                    self.touch_target(target, event);
                }
                return;
            }
        };
        if let Some(target) = target {
            self.touch_target(target, event);
        }
    }

    fn touch_target(&mut self, window: WindowId, event: Touch) {
        if self.desk.state(window).is_none_or(|state| state.closing) {
            return;
        }
        if self.fence_admits(window, || super::fence::Held::Touch(event)) {
            return;
        }
        self.touch_in(window, event);
        self.note_field_wait(window, || super::fence::Held::Touch(event));
    }

    pub(super) fn touch_in(&mut self, target: WindowId, event: Touch) {
        let window = Some(target);
        match event {
            Touch::Down {
                id,
                serial,
                time,
                position,
            } => {
                let Some(window) = window.filter(|w| self.desk.state(*w).is_some()) else {
                    return;
                };
                if !self.desk.touches.accepts_down(id, position) {
                    return;
                }
                self.input_serial(serial, true);
                let occupied = self.desk.pointer_input_occupied();
                let claimed = self.touch_callback(window, event);
                if claimed {
                    self.desk.touch_frames.insert(window);
                    self.desk.rich_touches.insert(id);
                    if !occupied {
                        self.desk.rich_touch_owner = Some(id);
                        self.suspend_mouse_hover();
                    }
                }
                let actions =
                    self.desk
                        .touches
                        .down(window, id, position, serial, time, claimed || occupied);
                self.contact_pointers(actions);
            }
            Touch::Motion { id, time, position } => {
                let Some(contact) = self.desk.touches.get(id) else {
                    return;
                };
                if !position.0.is_finite() || !position.1.is_finite() {
                    return;
                }
                if self.desk.rich_touches.contains(&id) {
                    self.desk.touch_frames.insert(contact.target);
                    self.touch_callback(contact.target, event);
                }
                let actions = self.desk.touches.motion(id, position, time);
                self.contact_pointers(actions);
            }
            Touch::Up { id, serial, time } => {
                let Some(contact) = self.desk.touches.get(id) else {
                    return;
                };
                self.input_serial(serial, false);
                if self.desk.rich_touches.contains(&id) {
                    self.desk.touch_frames.insert(contact.target);
                    self.touch_callback(contact.target, event);
                }
                self.desk.rich_touches.remove(&id);
                if self.desk.rich_touch_owner == Some(id) {
                    self.desk.rich_touch_owner = None;
                }
                let actions = self.desk.touches.up(id, serial, time);
                self.contact_pointers(actions);
            }
            Touch::Shape { id, .. } | Touch::Orientation { id, .. } => {
                if let Some(contact) = self.desk.touches.get(id) {
                    if self.desk.rich_touches.contains(&id) {
                        self.touch_callback(contact.target, event);
                    }
                }
            }
            Touch::Frame => {
                if self.desk.touch_frames.remove(&target) {
                    self.touch_callback(target, event);
                }
            }
            Touch::Cancel => {
                let rich: Vec<_> = self
                    .desk
                    .rich_touches
                    .iter()
                    .copied()
                    .filter(|id| {
                        self.desk
                            .touches
                            .get(*id)
                            .is_some_and(|contact| contact.target == target)
                    })
                    .collect();
                if !rich.is_empty() {
                    self.touch_callback(target, event);
                }
                for id in rich {
                    self.desk.rich_touches.remove(&id);
                    if self.desk.rich_touch_owner == Some(id) {
                        self.desk.rich_touch_owner = None;
                    }
                }
                self.desk.touch_frames.remove(&target);
                let actions = self.desk.touches.cancel_target(target);
                self.contact_pointers(actions);
            }
        }
        let forwarded = std::mem::take(&mut self.desk.forwarded_pointers);
        self.contact_pointers(forwarded);
    }
    fn touch_callback(&mut self, window: WindowId, event: Touch) -> bool {
        let occupied = self.desk.pointer_input_occupied();
        let owned = self.desk.rich_touch_owner.is_some_and(|owner| {
            self.desk
                .touches
                .get(owner)
                .is_some_and(|contact| contact.target == window)
                && match event {
                    Touch::Motion { id, .. }
                    | Touch::Up { id, .. }
                    | Touch::Shape { id, .. }
                    | Touch::Orientation { id, .. } => id == owner,
                    Touch::Cancel | Touch::Frame => true,
                    Touch::Down { .. } => false,
                }
        });
        self.desk.forwarded_pointers.clear();
        self.desk.forwarding_window = Some(window);
        let claimed = self.app.touch(&mut self.desk, window, event);
        self.desk.forwarding_window = None;
        let forwarded = std::mem::take(&mut self.desk.forwarded_pointers);
        if owned || (matches!(event, Touch::Down { .. }) && claimed && !occupied) {
            self.contact_pointers(forwarded);
        }
        claimed
    }
    pub(super) fn input_serial(&mut self, serial: u32, down: bool) {
        self.desk.serial = serial;
        if down {
            self.desk.pressed = serial;
        }
        self.desk.input.clipboard.serial(serial);
    }
    pub(super) fn contact_pointers(&mut self, actions: Vec<Pointer<WindowId>>) {
        for event in actions {
            if self.desk.state(event.target).is_none_or(|state| {
                state.closing && !matches!(event.kind, super::PointerEventKind::Leave { .. })
            }) {
                continue;
            }
            match event.kind {
                super::PointerEventKind::Enter { .. } => self.suspend_mouse_hover(),
                super::PointerEventKind::Press { button, .. } => {
                    self.desk.contact_buttons.insert(button);
                }
                super::PointerEventKind::Release { button, .. } => {
                    self.desk.contact_buttons.remove(&button);
                }
                super::PointerEventKind::Leave { .. } => self.desk.contact_buttons.clear(),
                _ => {}
            }
            if matches!(event.kind, super::PointerEventKind::Leave { .. })
                || (matches!(
                    event.kind,
                    super::PointerEventKind::Release {
                        button: super::BTN_LEFT,
                        ..
                    }
                ) && !self.desk.carry.carrying())
            {
                self.desk.press_serial = None;
            }
            if matches!(event.kind, super::PointerEventKind::Leave { .. })
                && !A::ROUTES_ITS_OWN_FIELDS
            {
                let mut fields = self.app.fields(event.target);
                self.desk.input.release(&mut fields);
            }
            if let super::PointerEventKind::Press {
                serial,
                button: super::BTN_LEFT,
                ..
            } = event.kind
            {
                self.desk.press_serial = Some(serial);
            }
            match event.kind {
                super::PointerEventKind::Press { serial, .. } => self.input_serial(serial, true),
                super::PointerEventKind::Release { serial, .. } => self.input_serial(serial, false),
                _ => {}
            }
            self.desk.note(event.target, super::FrameTrigger::Pointer);
            // A touch serial may start a drag, but is never a wl_pointer
            // enter serial and must not be used to name that pointer's cursor.
            if seeddesk_ui::appearance::pointer_input(match event.kind {
                super::PointerEventKind::Press { .. } => Some(true),
                super::PointerEventKind::Release { .. } => Some(false),
                _ => None,
            }) {
                let pointer = PointerEvent {
                    position: event.position,
                    kind: event.kind,
                };
                if !self.fence_admits(event.target, || {
                    super::fence::Held::Contact(pointer.clone())
                }) {
                    self.contact_pointer_at(
                        event.target,
                        &pointer,
                        self.desk
                            .input
                            .event_at()
                            .unwrap_or_else(|| self.desk.now()),
                    );
                    self.note_field_wait(event.target, || {
                        super::fence::Held::Contact(pointer.clone())
                    });
                }
            }
            self.carry_out_drag();
        }
        self.resume_mouse_hover();
    }
    pub(super) fn contact_pointer_at(
        &mut self,
        window: WindowId,
        pointer: &PointerEvent,
        at: std::time::Instant,
    ) {
        match pointer.kind {
            super::PointerEventKind::Press { serial, .. } => self.input_serial(serial, true),
            super::PointerEventKind::Release { serial, .. } => self.input_serial(serial, false),
            _ => {}
        }
        self.desk.delivering = super::presses::serial_of(&pointer.kind);
        self.pointer_event_at(window, pointer, at);
        self.desk.delivering = None;
    }

    pub(super) fn cancel_contacts(&mut self, window: WindowId) {
        self.desk
            .forwarded_pointers
            .retain(|event| event.target != window);
        if self.desk.touches.targets().contains(&window) {
            let rich: Vec<_> = self
                .desk
                .rich_touches
                .iter()
                .copied()
                .filter(|id| {
                    self.desk
                        .touches
                        .get(*id)
                        .is_some_and(|c| c.target == window)
                })
                .collect();
            if !rich.is_empty() {
                self.touch_callback(window, Touch::Cancel);
            }
            for id in rich {
                self.desk.rich_touches.remove(&id);
                if self.desk.rich_touch_owner == Some(id) {
                    self.desk.rich_touch_owner = None;
                }
            }
            let actions = self.desk.touches.cancel_target(window);
            self.contact_pointers(actions);
        }
        self.desk.touch_frames.remove(&window);
        self.cancel_tablet_window(window);
    }
    pub(super) fn touch_removed(&mut self) {
        self.touch_arrived(None, Touch::Cancel);
        if let Some(touch) = self.desk.wire().touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
        }
    }
}

impl<A: Application> Dispatch<WlTouch, ()> for Shell<A> {
    fn event(
        state: &mut Self,
        proxy: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.desk.wire().touch.as_ref() != Some(proxy) {
            return;
        }
        let (window, event) = match event {
            wl_touch::Event::Down {
                serial,
                time,
                surface,
                id,
                x,
                y,
            } => (
                state.desk.window_of(&surface),
                Touch::Down {
                    id,
                    serial,
                    time,
                    position: (x, y),
                },
            ),
            wl_touch::Event::Up { serial, time, id } => (None, Touch::Up { id, serial, time }),
            wl_touch::Event::Motion { time, id, x, y } => (
                None,
                Touch::Motion {
                    id,
                    time,
                    position: (x, y),
                },
            ),
            wl_touch::Event::Shape { id, major, minor } => {
                (None, Touch::Shape { id, major, minor })
            }
            wl_touch::Event::Orientation { id, orientation } => (
                None,
                Touch::Orientation {
                    id,
                    degrees: orientation,
                },
            ),
            wl_touch::Event::Frame => (None, Touch::Frame),
            wl_touch::Event::Cancel => (None, Touch::Cancel),
            _ => return,
        };
        state.touch_arrived(window, event);
    }
}
