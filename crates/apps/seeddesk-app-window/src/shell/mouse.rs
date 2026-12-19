//! Native mouse transport survives another input source owning UI delivery.
use super::{Application, PointerEvent, PointerEventKind, Shell, WindowId};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Input {
    hover: Option<(WindowId, PointerEvent)>,
    delivered: Option<WindowId>,
    suppressed: BTreeSet<u32>,
    deferred: bool,
}

impl Input {
    fn observe(
        &mut self,
        window: WindowId,
        event: &PointerEvent,
        occupied: bool,
        was_pressed: bool,
    ) -> bool {
        match event.kind {
            PointerEventKind::Enter { .. } => self.hover = Some((window, event.clone())),
            PointerEventKind::Leave { .. } => {
                if self
                    .hover
                    .as_ref()
                    .is_some_and(|(owner, _)| *owner == window)
                {
                    self.hover = None;
                }
            }
            _ => {
                if let Some((owner, hover)) = &mut self.hover {
                    if *owner == window {
                        hover.position = event.position;
                    }
                }
            }
        }
        let deliver = match event.kind {
            PointerEventKind::Press { button, .. } => {
                if occupied || !self.suppressed.is_empty() {
                    self.suppressed.insert(button);
                    false
                } else {
                    true
                }
            }
            PointerEventKind::Release { button, .. } => {
                let suppressed = self.suppressed.remove(&button);
                !occupied && !suppressed && was_pressed
            }
            _ => !occupied && self.suppressed.is_empty(),
        };
        if deliver {
            match event.kind {
                PointerEventKind::Enter { .. } => self.delivered = Some(window),
                PointerEventKind::Leave { .. } if self.delivered == Some(window) => {
                    self.delivered = None;
                }
                _ => {}
            }
        } else {
            self.deferred = true;
        }
        deliver
    }

    pub(super) fn window_closed(&mut self, window: WindowId) {
        if self
            .hover
            .as_ref()
            .is_some_and(|(owner, _)| *owner == window)
        {
            self.hover = None;
        }
        if self.delivered == Some(window) {
            self.delivered = None;
        }
    }
}

impl<A: Application> Shell<A> {
    /// Clears hover/pressed state and ends mouse-owned field drags when the mouse disappears
    /// (unlike Leave, where a button may still be held outside), leaving touch/pen drags and field
    /// text/selection intact.
    pub(super) fn mouse_lost(&mut self) {
        let contact = !self.desk.contact_buttons.is_empty()
            || self.desk.rich_touch_owner.is_some()
            || self.desk.touches.owns_pointer()
            || self.desk.tablets.owns_pointer();
        if !contact {
            // Every field gesture this mouse began ends, in every window and
            // host, including windows that route their own fields.
            crate::field::mouse_lost();
            for state in &mut self.desk.windows {
                state.commands.forget_window_buttons();
            }
        }
        let pointed = self.mouse_removed();
        let mut changed = false;
        if let (Some(window), false) = (pointed, contact) {
            if let Some(index) = self.desk.windows.iter().position(|s| s.id == window) {
                let state = &mut self.desk.windows[index];
                changed |= self.desk.input.release(&mut state.commands);
            }
            if !A::ROUTES_ITS_OWN_FIELDS {
                let mut fields = self.app.fields(window);
                changed |= self.desk.input.release(&mut fields);
            }
        }
        // The window the pointer was over is told it left, so nothing stays
        // hovered or held by a pointer that is no longer there.
        if let Some(window) = pointed {
            changed |= self
                .app
                .pointer(&mut self.desk, window, &super::left_by_pointer());
            if changed {
                self.desk.redraw(window);
            }
        }
    }

    pub(super) fn mouse_removed(&mut self) -> Option<WindowId> {
        let delivered = self.desk.mouse.delivered;
        self.desk.mouse = Default::default();
        self.desk.pointer_buttons.clear();
        self.desk.pointed = None;
        if !self.desk.contact_buttons.contains(&super::BTN_LEFT) {
            self.desk.press_serial = None;
        }
        delivered
    }

    /// Record every genuine mouse event, even when controls cannot receive it.
    pub(super) fn mouse_arrived(&mut self, window: WindowId, event: &PointerEvent) -> bool {
        let occupied = !self.desk.contact_buttons.is_empty()
            || self.desk.rich_touch_owner.is_some()
            || self.desk.touches.owns_pointer()
            || self.desk.tablets.owns_pointer();
        let was_pressed = match event.kind {
            PointerEventKind::Press { button, .. } => {
                self.desk.pointer_buttons.insert(button);
                false
            }
            PointerEventKind::Release { button, .. } => self.desk.pointer_buttons.remove(&button),
            PointerEventKind::Enter { .. } => {
                self.desk.pointed = Some(window);
                false
            }
            PointerEventKind::Leave { .. } => {
                if self.desk.pointed == Some(window) {
                    self.desk.pointed = None;
                }
                false
            }
            _ => false,
        };
        let deliver = self
            .desk
            .mouse
            .observe(window, event, occupied, was_pressed);
        if !deliver {
            // Cursor authority belongs only to native enter/leave serials.
            if let Some(wire) = self.desk.wire.as_deref_mut() {
                wire.cursor.update_shape(&event.kind, self.desk.shape);
            }
        }
        deliver
    }

    pub(super) fn suspend_mouse_hover(&mut self) {
        self.desk.mouse.deferred = true;
        if let Some(window) = self.desk.mouse.delivered.take() {
            self.pointer_event(window, &super::left_by_pointer());
        }
    }

    pub(super) fn resume_mouse_hover(&mut self) {
        if !self.desk.mouse.deferred
            || !self.desk.pointer_buttons.is_empty()
            || !self.desk.contact_buttons.is_empty()
            || self.desk.rich_touch_owner.is_some()
            || self.desk.touches.owns_pointer()
            || self.desk.tablets.owns_pointer()
        {
            return;
        }
        self.desk.mouse.deferred = false;
        if let Some((window, event)) = self.desk.mouse.hover.clone() {
            if self.desk.state(window).is_some_and(|state| !state.closing) {
                self.pointer_arrived(window, &event);
            }
        }
    }
}
