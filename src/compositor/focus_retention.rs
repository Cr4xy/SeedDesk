//! Client-visible focus retained independently of physical input routing.
use super::*;
use smithay::input::pointer::{GestureHoldEndEvent, PointerTarget};

#[derive(Default)]
pub(super) struct RetainedInput {
    pub(super) keyboards: Vec<KeyboardFocusTarget>,
    pub(super) pointers: Vec<WlSurface>,
    pub(super) keys: Vec<Keycode>,
    pub(super) modifiers: ModifiersState,
    pub(super) buttons: Vec<u32>,
    pub(super) pointer_serials: Vec<(WlSurface, Serial)>,
    pub(super) physical_pointer_position: Option<(WlSurface, SmithayPoint<f64, Logical>)>,
    pub(super) pointer_resources: Vec<(
        WlSurface,
        Vec<smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer>,
    )>,
    pub(super) current_cursor: Option<CursorImageStatus>,
    pub(super) cursors: Vec<(WlSurface, CursorImageStatus)>,
}

impl WaylandState {
    pub(super) fn retains_input_focus(&self, surface: &WlSurface) -> bool {
        self.window_drawing(surface).is_some_and(|id| {
            self.windows.iter().any(|window| {
                window.id == id && window.presented() && window.presentation.retain_focus
            }) && !self.window_client_is_controlled(id)
                && self.desktop_appearance.gpu_scene.accepts_window_input(id)
        })
    }

    /// Revoke stale claims before assigning a new protocol focus. A return
    /// keeps its existing enter until the target's enter callback adopts it.
    pub(super) fn reconcile_retained_input(&mut self, next: Option<&KeyboardFocusTarget>) {
        let seat = self.seat.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let previous = std::mem::take(&mut self.retained_input.keyboards);
        for target in previous {
            if !target.alive() {
                continue;
            }
            if Some(&target) == next || self.retains_input_focus(target.surface()) {
                self.retained_input.keyboards.push(target);
            } else {
                match &target {
                    KeyboardFocusTarget::Wayland(surface) => {
                        KeyboardTarget::leave(surface, &seat, self, serial)
                    }
                    KeyboardFocusTarget::X11 { window, .. } => {
                        KeyboardTarget::leave(window.as_ref(), &seat, self, serial)
                    }
                }
            }
        }
    }

    pub(super) fn reconcile_retained_pointer(&mut self, next: Option<&WlSurface>, time: u32) {
        let seat = self.seat.clone();
        let serial = SERIAL_COUNTER.next_serial();
        self.retained_input
            .pointer_serials
            .retain(|(surface, _)| surface.alive());
        self.retained_input
            .cursors
            .retain(|(surface, _)| surface.alive());
        self.retained_input
            .pointer_resources
            .retain_mut(|(surface, pointers)| {
                pointers.retain(Resource::is_alive);
                surface.alive()
            });
        let previous = std::mem::take(&mut self.retained_input.pointers);
        for surface in previous {
            if !surface.alive() {
                continue;
            }
            if next == Some(&surface)
                || (self.retains_input_focus(&surface)
                    && !next.is_some_and(|target| target.client() == surface.client()))
            {
                self.retained_input.pointers.push(surface);
            } else {
                PointerTarget::leave(&surface, &seat, self, serial, time);
                self.forget_retained_cursor(&surface);
            }
        }
    }

    pub(super) fn forget_retained_cursor(&mut self, surface: &WlSurface) {
        self.retained_input
            .pointer_resources
            .retain(|(old, _)| old != surface && old.alive());
        self.retained_input
            .pointer_serials
            .retain(|(old, _)| old != surface && old.alive());
        self.retained_input
            .cursors
            .retain(|(old, _)| old != surface && old.alive());
    }

    pub(super) fn retained_cursor_request(&self, client: &Client, serial: u32) -> bool {
        let Some(target) = self.pointer.current_focus() else {
            return false;
        };
        self.pointer.last_enter().map(u32::from) != Some(serial)
            && target.client().as_ref() == Some(client)
            && self
                .retained_input
                .pointer_serials
                .iter()
                .any(|(surface, enter)| surface == &target.0 && u32::from(*enter) == serial)
    }

    pub(super) fn retained_window_at(&self, point: crate::model::Point) -> Option<u64> {
        let (surface, _) = self.pointer_focus_at(point)?;
        self.retains_input_focus(&surface)
            .then(|| self.window_drawing(&surface))
            .flatten()
    }

    pub(super) fn clear_retained_input(&mut self) {
        for window in &mut self.windows {
            window.presentation.retain_focus = false;
        }
        self.reconcile_retained_input(None);
        self.reconcile_retained_pointer(
            None,
            SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()).as_millis(),
        );
    }

    pub(super) fn retains_background_focus(&self, surface: &WlSurface) -> bool {
        self.retains_input_focus(surface) && self.window_drawing(surface) != self.focused_window
    }

    pub(super) fn retain_keyboard_leave(
        &mut self,
        target: &KeyboardFocusTarget,
        serial: Serial,
    ) -> bool {
        let keys = std::mem::take(&mut self.retained_input.keys);
        if !self.retains_input_focus(target.surface()) {
            return false;
        }
        // Focus loss ordinarily releases all logical keys. Retention must do
        // that explicitly, including modifiers and client-side key repeat.
        let time = SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()).as_millis();
        for key in keys {
            self.deliver_keyboard_key(target.surface(), key, KeyState::Released, serial, time);
        }
        // KeyboardTarget callbacks run with Smithay's keyboard mutex held.
        // Use the last delivered modifiers instead of re-entering the handle.
        let mods = self.retained_input.modifiers.serialized;
        for keyboard in self.client_keyboards(target.surface()) {
            keyboard.modifiers(serial.into(), 0, 0, mods.locked, mods.layout_effective);
        }
        if !self.retained_input.keyboards.contains(target) {
            self.retained_input.keyboards.push(target.clone());
        }
        true
    }

    pub(super) fn resume_keyboard_enter(
        &mut self,
        target: &KeyboardFocusTarget,
        keys: &[Keycode],
        serial: Serial,
    ) -> bool {
        self.retained_input.keys = keys.to_vec();
        let Some(index) = self
            .retained_input
            .keyboards
            .iter()
            .position(|old| old == target)
        else {
            return false;
        };
        self.retained_input.keyboards.remove(index);
        let time = SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()).as_millis();
        for key in keys {
            self.deliver_keyboard_key(target.surface(), *key, KeyState::Pressed, serial, time);
        }
        true
    }

    pub(super) fn retain_pointer_leave(
        &mut self,
        surface: &WlSurface,
        serial: Serial,
        time: u32,
    ) -> bool {
        let buttons = std::mem::take(&mut self.retained_input.buttons);
        if !self.retains_input_focus(surface) {
            self.forget_retained_cursor(surface);
            return false;
        }
        let seat = self.seat.clone();
        // A gesture spanning the handoff must finish on its original client.
        // These raw protocol calls send nothing unless a gesture is active.
        PointerTarget::gesture_swipe_end(
            surface,
            &seat,
            self,
            &SeatGestureSwipeEndEvent {
                serial,
                time,
                cancelled: true,
            },
        );
        PointerTarget::gesture_pinch_end(
            surface,
            &seat,
            self,
            &SeatGesturePinchEndEvent {
                serial,
                time,
                cancelled: true,
            },
        );
        PointerTarget::gesture_hold_end(
            surface,
            &seat,
            self,
            &GestureHoldEndEvent {
                serial,
                time,
                cancelled: true,
            },
        );
        for button in buttons {
            PointerTarget::button(
                surface,
                &seat,
                self,
                &SeatButtonEvent {
                    serial,
                    time,
                    button,
                    state: ButtonState::Released,
                },
            );
        }
        PointerTarget::frame(surface, &seat, self);
        if !self.retained_input.pointers.contains(surface) {
            let pointers = self.client_pointers(surface);
            self.retained_input
                .pointer_resources
                .push((surface.clone(), pointers));
            self.retained_input.pointers.push(surface.clone());
            self.retained_input.cursors.push((
                surface.clone(),
                self.retained_input
                    .current_cursor
                    .clone()
                    .unwrap_or(CursorImageStatus::Named(CursorIcon::Default)),
            ));
        }
        true
    }
}
