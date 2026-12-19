//! Queues one window's incoming events (with modifiers and arrival time) while a field awaits
//! background long-line layout (`Input::holding`) so shortcuts and closes act in order on the
//! settled field without blocking the UI thread.
//! Other windows are not held.

use super::{Application, Modifiers, PointerEvent, Shell, TextTransaction, WindowId};
use crate::field_input::Host;
use smithay_client_toolkit::seat::keyboard::KeyEvent;
use std::collections::VecDeque;
use std::time::Instant;

#[derive(Clone)]
pub(super) enum Held {
    Key { event: KeyEvent, repeat: bool },
    KeyUp(KeyEvent),
    Pointer(PointerEvent),
    Contact(PointerEvent),
    Composition(TextTransaction),
    Close,
    Touch(super::Touch),
    Tablet(super::TabletToolEvent),
}
/// Typed text is wiped when it is dropped: it may be a password's.
impl Drop for Held {
    fn drop(&mut self) {
        match self {
            Self::Key { event, .. } | Self::KeyUp(event) => {
                if let Some(text) = &mut event.utf8 {
                    seeddesk_private_text::wipe_text(text);
                }
            }
            Self::Composition(transaction) => {
                if let Some(text) = &mut transaction.update.commit {
                    seeddesk_private_text::wipe_text(text);
                }
                if let Some(preedit) = &mut transaction.update.preedit {
                    seeddesk_private_text::wipe_text(&mut preedit.text);
                }
            }
            _ => {}
        }
    }
}

pub(super) struct Arrived {
    event: Held,
    modifiers: Modifiers,
    at: Instant,
    command: Option<u32>,
    /// The serial of the last press when it arrived, which a key's is.
    pressed: u32,
}

/// Per-window input fence state, including the held trigger event that falls back to the app if the
/// field does not claim it.
pub(super) struct Fence {
    window: WindowId,
    field: u64,
    events: VecDeque<Arrived>,
    trigger: Option<Arrived>,
}

impl Fence {
    pub(super) fn window(&self) -> WindowId {
        self.window
    }
}

impl<A: Application> Shell<A> {
    fn arrived(&self, event: Held) -> Arrived {
        let command = match &event {
            Held::Key { event, .. } | Held::KeyUp(event) => self.desk.command_keysym(event),
            _ => None,
        };
        Arrived {
            event,
            command,
            pressed: self.desk.pressed,
            modifiers: self.desk.modifiers,
            at: self
                .desk
                .input
                .event_at()
                .unwrap_or_else(|| self.desk.now()),
        }
    }

    /// Hold `event` for `window` when its input is held. Answers whether it
    /// was, in which case nothing else may see it now.
    pub(super) fn fence_admits(&mut self, window: WindowId, event: impl FnOnce() -> Held) -> bool {
        if !self.desk.fences.iter().any(|fence| fence.window == window) {
            return false;
        }
        let arrived = self.arrived(event());
        if let Some(fence) = self.desk.fences.iter_mut().find(|f| f.window == window) {
            fence.events.push_back(arrived);
        }
        true
    }

    pub(super) fn queued_touch_window(&self, id: i32) -> Option<WindowId> {
        self.desk.fences.iter().find_map(|fence| {
            fence.events.iter().any(|arrived| {
                matches!(&arrived.event, Held::Touch(super::Touch::Down { id: down, .. }) if *down == id)
            }).then_some(fence.window)
        })
    }

    pub(super) fn queued_touch_windows(&self) -> Vec<WindowId> {
        self.desk
            .fences
            .iter()
            .filter(|fence| {
                fence
                    .events
                    .iter()
                    .any(|arrived| matches!(arrived.event, Held::Touch(_)))
            })
            .map(|fence| fence.window)
            .collect()
    }

    /// After `trigger` reached `window`'s fields: if one of them now waits,
    /// hold that window's input from here on.
    pub(super) fn note_field_wait(&mut self, window: WindowId, trigger: impl FnOnce() -> Held) {
        let Some(field) = self.desk.input.take_new_hold() else {
            return;
        };
        if !self.desk.input.holds(field)
            || self.desk.fences.iter().any(|fence| fence.window == window)
        {
            return;
        }
        let trigger = Some(self.arrived(trigger()));
        self.desk.fences.push(Fence {
            window,
            field,
            events: VecDeque::new(),
            trigger,
        });
    }

    pub(super) fn report_layout_failures(&mut self) {
        while let Some(field) = self.desk.input.take_layout_failure() {
            let window = self
                .desk
                .fences
                .iter()
                .find(|fence| fence.field == field)
                .map(|fence| fence.window)
                .or_else(|| self.desk.key_window());
            if let Some(window) =
                window.filter(|window| self.desk.state(*window).is_some_and(|state| !state.closing))
            {
                self.app.field_layout_failed(&mut self.desk, window);
            }
        }
    }

    /// Drains fenced windows by delivering queued events in order, stopping immediately if a
    /// replayed event triggers another field wait; input for gone or closing windows is dropped.
    pub(super) fn release_fences(&mut self) {
        self.desk.input.set_window_routed(!A::ROUTES_ITS_OWN_FIELDS);
        let windows: Vec<_> = self.desk.fences.iter().map(|fence| fence.window).collect();
        for window in windows {
            self.release_fence(window);
        }
    }

    fn release_fence(&mut self, window: WindowId) {
        let Some(at) = self.desk.fences.iter().position(|f| f.window == window) else {
            return;
        };
        let field = self.desk.fences[at].field;
        if self.desk.state(window).is_none_or(|state| state.closing) {
            self.desk.fences.remove(at);
            self.desk.input.forget_held(field);
            return;
        }
        let overlay = self
            .desk
            .windows
            .iter()
            .position(|state| state.id == window && state.commands.mode.is_some());
        let mut changed = false;
        if let Some(index) = overlay {
            let fields = &mut self.desk.windows[index].commands;
            if crate::field_input::Host::text_field(fields).map(|view| view.field.token().0)
                == Some(field)
            {
                changed = self.desk.input.replay_held(fields);
            } else {
                self.desk.input.unclaim(field);
            }
        } else if !A::ROUTES_ITS_OWN_FIELDS {
            let mut fields = self.app.fields(window);
            if fields.text_field().map(|view| view.field.token().0) == Some(field) {
                changed = self.desk.input.replay_held(&mut fields);
            } else {
                self.desk.input.unclaim(field);
            }
        }
        self.report_layout_failures();
        if self.desk.state(window).is_none_or(|state| state.closing) {
            self.desk.fences.remove(at);
            self.desk.input.forget_held(field);
            return;
        }
        if changed {
            if matches!(
                self.desk.fences[at].trigger.as_ref().map(|a| &a.event),
                Some(Held::Key { .. })
            ) {
                self.app.typed_into_field(&mut self.desk, window);
            }
            self.app.field_changed(&mut self.desk, window);
            self.desk.redraw(window);
        }
        // The shell holds exactly one trigger in Input; later raw events
        // live in this fence. A self-routing host may return that trigger
        // when it switched fields in its own poll.
        if self.desk.input.take_unclaimed_for(field).is_some() {
            if let Some(trigger) = self.desk.fences[at].trigger.take() {
                self.unclaimed(window, trigger);
            }
        }
        // A window that routes its fields itself moves its field input
        // along in its own poll and hands back what comes back.
        let Some(at) = self.desk.fences.iter().position(|f| f.window == window) else {
            return;
        };
        if self.desk.state(window).is_none_or(|state| state.closing) {
            self.desk.fences.remove(at);
            self.desk.input.forget_held(field);
            return;
        }
        if self.desk.input.holds(field) {
            return;
        }
        let mut fence = self.desk.fences.remove(at);
        while let Some(arrived) = fence.events.pop_front() {
            self.dispatch_arrived(window, arrived);
            if self.desk.state(window).is_none_or(|state| state.closing) {
                return;
            }
            // A handed-on event made a field wait again: the rest waits
            // behind it.
            if let Some(again) = self.desk.fences.iter_mut().find(|f| f.window == window) {
                again.events.extend(fence.events.drain(..));
                return;
            }
        }
    }

    fn dispatch_arrived(&mut self, window: WindowId, arrived: Arrived) {
        let Arrived {
            mut event,
            modifiers,
            at,
            command,
            pressed,
        } = arrived;
        let now = std::mem::replace(&mut self.desk.modifiers, modifiers);
        let previous_at = self.desk.input.set_event_at(Some(at));
        match &mut event {
            Held::Key { event, repeat } => {
                self.desk.delivering = (!*repeat).then_some(pressed);
                self.key_in(window, event, *repeat, command);
                self.desk.delivering = None;
            }
            Held::KeyUp(event) => self.key_released_in(window, event, command),
            Held::Pointer(event) => self.pointer_delivered_at(window, event, at),
            Held::Contact(event) => self.contact_pointer_at(window, event, at),
            Held::Composition(transaction) => {
                self.composition_arrived(window, transaction.clone());
            }
            Held::Close => self.close_request(window),
            Held::Touch(event) => self.touch_in(window, *event),
            Held::Tablet(event) => self.tablet_in(window, *event),
        }
        self.note_field_wait(window, || event.clone());
        self.desk.input.set_event_at(previous_at);
        self.desk.modifiers = now;
    }

    /// The event a field held and then did not take, given to the app alone,
    /// as it would have been had no field waited.
    fn unclaimed(&mut self, window: WindowId, arrived: Arrived) {
        let Arrived {
            mut event,
            modifiers,
            at,
            command,
            pressed,
        } = arrived;
        let now = std::mem::replace(&mut self.desk.modifiers, modifiers);
        let previous_at = self.desk.input.set_event_at(Some(at));
        let previous = self.desk.input.set_unclaimed_route(true);
        match &mut event {
            Held::Key { event, repeat } => {
                let key = self.key_of(event, *repeat, command);
                self.desk.delivering = (!*repeat).then_some(pressed);
                if self.app.key(&mut self.desk, window, &key) {
                    self.desk.redraw(window);
                }
                self.desk.delivering = None;
            }
            Held::Pointer(event) | Held::Contact(event) => {
                self.desk.delivering = super::presses::serial_of(&event.kind);
                if self.app.pointer(&mut self.desk, window, event) {
                    self.desk.redraw(window);
                }
                self.desk.delivering = None;
            }
            Held::KeyUp(_)
            | Held::Composition(_)
            | Held::Close
            | Held::Touch(_)
            | Held::Tablet(_) => {}
        }
        self.desk.input.set_unclaimed_route(previous);
        self.desk.input.set_event_at(previous_at);
        self.note_field_wait(window, || event.clone());
        self.desk.modifiers = now;
    }
}
