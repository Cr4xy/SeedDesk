//! Mutator's separate Wayland owner uses the same captured-contact adapter.
use super::Mutator;
use seeddesk_client_input::{Contacts, Touch};
use smithay_client_toolkit::{
    seat::pointer::{PointerEvent, PointerEventKind},
    shell::WaylandSurface,
};
use std::collections::BTreeSet;
use wayland_client::{
    protocol::{
        wl_seat::WlSeat,
        wl_touch::{self, WlTouch},
    },
    Connection, Dispatch, Proxy, QueueHandle,
};

#[derive(Default)]
pub(super) struct Input {
    touch: Option<WlTouch>,
    seat: Option<WlSeat>,
    pub(super) contacts: Contacts<()>,
    mouse_buttons: BTreeSet<u32>,
    suppressed: BTreeSet<u32>,
    hover: Option<PointerEvent>,
    mouse_seat: Option<WlSeat>,
    deferred: bool,
}
impl Input {
    pub(super) fn acquire(&mut self, queue: &QueueHandle<Mutator>, seat: &WlSeat) {
        if self.touch.is_none() {
            self.touch = Some(seat.get_touch(queue, ()));
            self.seat = Some(seat.clone());
        }
    }
}
impl Mutator {
    pub(super) fn native_pointer_input(&mut self, seat: Option<WlSeat>, events: &[PointerEvent]) {
        self.touch.mouse_seat = seat.clone();
        let mut accepted = Vec::new();
        for event in events {
            if event.surface != *self.window.wl_surface() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    self.pointer_enter_serial = Some(serial);
                    self.touch.hover = Some(event.clone());
                }
                PointerEventKind::Leave { .. } => {
                    self.pointer_enter_serial = None;
                    self.touch.hover = None;
                }
                _ => {
                    if let Some(hover) = &mut self.touch.hover {
                        hover.position = event.position;
                    }
                }
            }
            let occupied = self.touch.contacts.owns_pointer();
            let deliver = match event.kind {
                PointerEventKind::Press { button, .. } => {
                    self.touch.mouse_buttons.insert(button);
                    if occupied || !self.touch.suppressed.is_empty() {
                        self.touch.suppressed.insert(button);
                        false
                    } else {
                        true
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    let held = self.touch.mouse_buttons.remove(&button);
                    let suppressed = self.touch.suppressed.remove(&button);
                    held && !suppressed && !occupied
                }
                _ => !occupied && self.touch.suppressed.is_empty(),
            };
            if deliver {
                accepted.push(event.clone());
            } else {
                self.touch.deferred = true;
            }
        }
        self.deliver_pointer_events(seat, &accepted, true);
        self.resume_touch_mouse();
    }
    pub(super) fn touch_mouse_removed(&mut self) {
        self.touch.mouse_buttons.clear();
        self.touch.suppressed.clear();
        self.touch.hover = None;
        self.touch.mouse_seat = None;
        self.touch.deferred = false;
    }
    fn resume_touch_mouse(&mut self) {
        if self.touch.deferred
            && !self.touch.contacts.owns_pointer()
            && self.touch.mouse_buttons.is_empty()
        {
            self.touch.deferred = false;
            if let Some(hover) = self.touch.hover.clone() {
                self.deliver_pointer_events(self.touch.mouse_seat.clone(), &[hover], true);
            }
        }
    }
    pub(super) fn touch_input(&mut self, event: Touch) {
        let actions = match event {
            Touch::Down {
                id,
                serial,
                time,
                position,
            } => self.touch.contacts.down(
                (),
                id,
                position,
                serial,
                time,
                self.buttons.armed().is_some()
                    || self.pointer_drag.is_some()
                    || !self.touch.mouse_buttons.is_empty(),
            ),
            Touch::Motion { id, time, position } => self.touch.contacts.motion(id, position, time),
            Touch::Up { id, serial, time } => self.touch.contacts.up(id, serial, time),
            Touch::Cancel => self.touch.contacts.cancel(),
            _ => Vec::new(),
        };
        let surface = self.window.wl_surface().clone();
        let events: Vec<_> = actions
            .into_iter()
            .map(|action| PointerEvent {
                surface: surface.clone(),
                position: action.position,
                kind: action.kind,
            })
            .collect();
        if !events.is_empty() {
            self.touch.deferred = true;
        }
        self.deliver_pointer_events(self.touch.seat.clone(), &events, false);
        self.resume_touch_mouse();
    }
    pub(super) fn cancel_touch(&mut self) {
        self.touch_input(Touch::Cancel);
    }
    pub(super) fn touch_seat_removed(&mut self, seat: &WlSeat) {
        if self.touch.seat.as_ref() == Some(seat) {
            self.touch_removed();
        }
    }
    pub(super) fn touch_removed(&mut self) {
        self.cancel_touch();
        if let Some(touch) = self.touch.touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
        }
        self.touch.seat = None;
    }
}
impl Dispatch<WlTouch, ()> for Mutator {
    fn event(
        state: &mut Self,
        proxy: &WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.touch.touch.as_ref() != Some(proxy) {
            return;
        }
        let event = match event {
            wl_touch::Event::Down {
                serial,
                time,
                surface,
                id,
                x,
                y,
            } if surface == *state.window.wl_surface() => Touch::Down {
                id,
                serial,
                time,
                position: (x, y),
            },
            wl_touch::Event::Motion { time, id, x, y } => Touch::Motion {
                id,
                time,
                position: (x, y),
            },
            wl_touch::Event::Up { serial, time, id } => Touch::Up { id, serial, time },
            wl_touch::Event::Cancel => Touch::Cancel,
            _ => return,
        };
        state.touch_input(event);
    }
}

#[cfg(test)]
#[path = "touch_tests.rs"]
mod tests;
