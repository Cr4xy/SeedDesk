//! Deliver isolated input state through a client's existing Wayland devices.
//!
//! A seat is input state, not permission for an application to discover a new
//! device. The physical and controlled contexts keep separate focus and grabs;
//! both deliver ordinary protocol events to the objects the client already
//! bound. No client must implement hotplug or know which context drives it.
use super::*;
use smithay::input::pointer::{
    AxisFrame, GestureHoldBeginEvent, GestureHoldEndEvent, PointerTarget,
};
use smithay::reexports::wayland_server::protocol::{
    wl_keyboard::WlKeyboard, wl_pointer::WlPointer,
};

/// Surface plus desktop-pixels-per-surface-pixel scale (1 for ordinary windows, fit factor for
/// fitted pictures); Smithay keeps the focus origin fixed through implicit grabs, so dividing by
/// scale maps to surface coords.
/// Two targets are the same focus iff they share the same WlSurface, even when a fitted picture's
/// scale changes.
#[derive(Clone, Debug)]
pub struct PointerFocusTarget(pub WlSurface, f64);

impl PointerFocusTarget {
    /// A surface shown at `scale` desktop pixels per pixel of its own.
    pub(super) fn shown_at(surface: WlSurface, scale: f64) -> Self {
        Self(surface, scale)
    }

    fn on_surface(&self, event: &SeatMotionEvent) -> SeatMotionEvent {
        SeatMotionEvent {
            location: SmithayPoint::from((event.location.x / self.1, event.location.y / self.1)),
            ..*event
        }
    }

    fn relative_on_surface(&self, event: &RelativeMotionEvent) -> RelativeMotionEvent {
        RelativeMotionEvent {
            delta: SmithayPoint::from((event.delta.x / self.1, event.delta.y / self.1)),
            delta_unaccel: SmithayPoint::from((
                event.delta_unaccel.x / self.1,
                event.delta_unaccel.y / self.1,
            )),
            ..*event
        }
    }
}

impl PartialEq for PointerFocusTarget {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for PointerFocusTarget {}

impl std::ops::Deref for PointerFocusTarget {
    type Target = WlSurface;
    fn deref(&self) -> &WlSurface {
        &self.0
    }
}

impl From<WlSurface> for PointerFocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self(surface, 1.0)
    }
}

impl From<KeyboardFocusTarget> for PointerFocusTarget {
    fn from(target: KeyboardFocusTarget) -> Self {
        Self(target.surface().clone(), 1.0)
    }
}

impl From<PointerFocusTarget> for WlSurface {
    fn from(target: PointerFocusTarget) -> Self {
        target.0
    }
}

impl IsAlive for PointerFocusTarget {
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl WaylandFocus for PointerFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.0))
    }
}

impl WaylandState {
    pub(super) fn client_keyboards(&self, surface: &WlSurface) -> Vec<WlKeyboard> {
        surface
            .client()
            .map(|client| self.keyboard.client_keyboards(&client).collect())
            .unwrap_or_default()
    }

    pub(super) fn client_has_keyboard(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|client| self.keyboard.client_keyboards(&client).next().is_some())
    }

    /// Desktop units per surface unit: 1.0 for Wayland clients (logical pixels), X server device
    /// scale for X11 surfaces whose geometry, regions, and positions are in device pixels.
    /// Convert every client-reported value through this before combining with desktop rectangles.
    pub(super) fn surface_client_scale(&self, surface: &WlSurface) -> f64 {
        surface
            .client()
            .map(|client| self.client_compositor_state(&client).client_scale())
            .unwrap_or(1.0)
    }

    fn deliver_pointer_enter(&mut self, surface: &WlSurface, event: &SeatMotionEvent) {
        let scale = self.surface_client_scale(surface);
        for pointer in self.client_pointers(surface) {
            if self
                .window_pointer_focus
                .iter()
                .any(|(bound, focus, _)| bound == &pointer && focus == surface)
            {
                continue;
            }
            self.window_pointer_focus.retain(|(bound, focus, _)| {
                if bound == &pointer {
                    bound.leave(event.serial.into(), focus);
                    false
                } else {
                    bound.is_alive()
                }
            });
            pointer.enter(
                event.serial.into(),
                surface,
                event.location.x * scale,
                event.location.y * scale,
            );
            self.window_pointer_focus
                .push((pointer, surface.clone(), event.serial));
        }
    }

    pub(super) fn client_pointers(&self, surface: &WlSurface) -> Vec<WlPointer> {
        surface
            .client()
            .map(|client| self.pointer.client_pointers(&client).collect())
            .unwrap_or_default()
    }

    pub(super) fn client_has_pointer(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|client| self.pointer.client_pointers(&client).next().is_some())
    }

    pub(super) fn initialize_physical_pointer(&self, seat: &Seat<Self>, pointer: &WlPointer) {
        if seat != &self.seat
            || PointerHandle::from_resource(pointer).as_ref() != Some(&self.pointer)
        {
            return;
        }
        let Some(target) = self.pointer.current_focus() else {
            return;
        };
        if target.0.client() != pointer.client() || self.retained_input.pointers.contains(&target.0)
        {
            return;
        }
        let Some((surface, position)) = &self.retained_input.physical_pointer_position else {
            return;
        };
        if surface != &target.0 {
            return;
        }
        let Some((_, serial)) = self
            .retained_input
            .pointer_serials
            .iter()
            .find(|(surface, _)| surface == &target.0)
        else {
            return;
        };
        self.enter_pointer_resource(pointer, surface, *serial, *position);
    }

    fn enter_pointer_resource(
        &self,
        pointer: &WlPointer,
        surface: &WlSurface,
        serial: Serial,
        position: SmithayPoint<f64, Logical>,
    ) {
        let scale = self.surface_client_scale(surface);
        pointer.enter(
            serial.into(),
            surface,
            position.x * scale,
            position.y * scale,
        );
        if pointer.version() >= 5 {
            pointer.frame();
        }
    }

    fn enter_new_retained_pointers(
        &mut self,
        surface: &WlSurface,
        position: SmithayPoint<f64, Logical>,
    ) {
        let previous = self
            .retained_input
            .pointer_resources
            .iter()
            .position(|(old, _)| old == surface)
            .map(|index| self.retained_input.pointer_resources.remove(index).1)
            .unwrap_or_default();
        let Some((_, serial)) = self
            .retained_input
            .pointer_serials
            .iter()
            .find(|(old, _)| old == surface)
        else {
            return;
        };
        for pointer in self.client_pointers(surface) {
            if !previous.contains(&pointer) {
                self.enter_pointer_resource(&pointer, surface, *serial, position);
            }
        }
    }

    pub(super) fn deliver_keyboard_enter(
        &mut self,
        surface: &WlSurface,
        keys: &[u8],
        serial: Serial,
    ) {
        for keyboard in self.client_keyboards(surface) {
            if self
                .window_keyboard_focus
                .iter()
                .any(|(bound, focus)| bound == &keyboard && focus == surface)
            {
                continue;
            }
            self.window_keyboard_focus.retain(|(bound, focus)| {
                if bound == &keyboard {
                    bound.leave(serial.into(), focus);
                    false
                } else {
                    bound.is_alive()
                }
            });
            keyboard.enter(serial.into(), surface, keys.to_vec());
            self.window_keyboard_focus.push((keyboard, surface.clone()));
        }
    }

    pub(super) fn deliver_keyboard_leave(&mut self, surface: &WlSurface, serial: Serial) {
        self.window_keyboard_focus.retain(|(keyboard, focus)| {
            if focus == surface {
                keyboard.leave(serial.into(), surface);
                false
            } else {
                keyboard.is_alive()
            }
        });
    }

    pub(super) fn deliver_keyboard_key(
        &self,
        surface: &WlSurface,
        key: Keycode,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        for keyboard in self.client_keyboards(surface) {
            keyboard.key(serial.into(), time, key.raw() - 8, state.into());
        }
    }

    pub(super) fn deliver_keyboard_modifiers(
        &self,
        surface: &WlSurface,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        let mods = modifiers.serialized;
        for keyboard in self.client_keyboards(surface) {
            keyboard.modifiers(
                serial.into(),
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            );
        }
    }

    pub(super) fn keyboard_map(&mut self, keyboard: &KeyboardHandle<Self>) -> String {
        keyboard.with_xkb_state(self, |context| {
            let xkb = context.xkb().lock().expect("keyboard state");
            // The borrowed keymap never leaves the locked XKB context or this thread.
            unsafe { xkb.keymap() }.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        })
    }

    pub(super) fn deliver_keyboard_map(&self, client: &Client, map: &str) -> Result<()> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = if self.keyboard_repeat.1 == 0 {
            without_key_repeat(map)?
        } else {
            map.to_owned()
        };
        let keymap = xkb::Keymap::new_from_string(
            &context,
            map,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .context("The keyboard layout could not be prepared.")?;
        let file = smithay::input::keyboard::KeymapFile::new(&keymap);
        for keyboard in self.keyboard.client_keyboards(client) {
            file.send(&keyboard)
                .context("The keyboard layout could not be delivered.")?;
            if keyboard.version() >= 4 {
                keyboard.repeat_info(self.keyboard_repeat.1, self.keyboard_repeat.0);
            }
        }
        Ok(())
    }
}

impl PointerTarget<WaylandState> for PointerFocusTarget {
    fn enter(&self, seat: &Seat<WaylandState>, data: &mut WaylandState, event: &SeatMotionEvent) {
        let event = &self.on_surface(event);
        if seat == &data.seat {
            data.retained_input.physical_pointer_position = Some((self.0.clone(), event.location));
            if let Some(index) = data
                .retained_input
                .pointers
                .iter()
                .position(|surface| surface == &self.0)
            {
                data.retained_input.pointers.remove(index);
                data.enter_new_retained_pointers(&self.0, event.location);
                if let Some(index) = data
                    .retained_input
                    .cursors
                    .iter()
                    .position(|(surface, _)| surface == &self.0)
                {
                    let (_, cursor) = data.retained_input.cursors.remove(index);
                    data.cursor_image(seat, cursor);
                }
                return;
            }
            data.forget_retained_cursor(&self.0);
            data.retained_input
                .pointer_serials
                .push((self.0.clone(), event.serial));
            return PointerTarget::enter(&self.0, seat, data, event);
        }
        data.deliver_pointer_enter(&self.0, event);
    }

    fn leave(&self, seat: &Seat<WaylandState>, data: &mut WaylandState, serial: Serial, time: u32) {
        if seat == &data.seat {
            if data.retain_pointer_leave(&self.0, serial, time) {
                return;
            }
            data.retained_input.physical_pointer_position = None;
            return PointerTarget::leave(&self.0, seat, data, serial, time);
        }
        with_pointer_constraint(&self.0, &data.pointer, |constraint| {
            if let Some(constraint) = constraint {
                if constraint.is_active() {
                    constraint.deactivate();
                }
            }
        });
        data.window_pointer_focus.retain(|(pointer, focus, _)| {
            if focus == &self.0 {
                pointer.leave(serial.into(), &self.0);
                if pointer.version() >= 5 {
                    pointer.frame();
                }
                false
            } else {
                pointer.is_alive()
            }
        });
    }

    fn motion(&self, seat: &Seat<WaylandState>, data: &mut WaylandState, event: &SeatMotionEvent) {
        let event = &self.on_surface(event);
        if seat != &data.seat {
            data.deliver_pointer_enter(&self.0, event);
        } else {
            data.retained_input.physical_pointer_position = Some((self.0.clone(), event.location));
        }
        let wire = data.seat.clone();
        PointerTarget::motion(&self.0, &wire, data, event);
    }
    /// Divide relative motion by surface scale so Xwayland and games reconcile it with absolute
    /// motion.
    fn relative_motion(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &RelativeMotionEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::relative_motion(&self.0, &wire, data, &self.relative_on_surface(event));
    }
    fn button(&self, seat: &Seat<WaylandState>, data: &mut WaylandState, event: &SeatButtonEvent) {
        if seat == &data.seat {
            note_pointer_button(&mut data.retained_input.buttons, event.button, event.state);
        }
        // This is where a press reaches a client, whichever surface the seat
        // or a popup grab routed it to, and so the press its menus may name.
        // A client with no pointer of its own hears nothing of it.
        if event.state == ButtonState::Pressed {
            let heard = data.client_has_pointer(&self.0);
            note_seat_press(
                seat,
                PressSource::Pointer,
                event.serial,
                heard.then_some(&self.0),
            );
        }
        let wire = data.seat.clone();
        PointerTarget::button(&self.0, &wire, data, event);
    }
    fn axis(&self, _: &Seat<WaylandState>, data: &mut WaylandState, frame: AxisFrame) {
        let wire = data.seat.clone();
        PointerTarget::axis(&self.0, &wire, data, frame);
    }
    fn frame(&self, _: &Seat<WaylandState>, data: &mut WaylandState) {
        let wire = data.seat.clone();
        PointerTarget::frame(&self.0, &wire, data);
    }
    fn gesture_swipe_begin(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGestureSwipeBeginEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_swipe_begin(&self.0, &wire, data, event);
    }
    fn gesture_swipe_update(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGestureSwipeUpdateEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_swipe_update(&self.0, &wire, data, event);
    }
    fn gesture_swipe_end(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGestureSwipeEndEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_swipe_end(&self.0, &wire, data, event);
    }
    fn gesture_pinch_begin(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGesturePinchBeginEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_pinch_begin(&self.0, &wire, data, event);
    }
    fn gesture_pinch_update(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGesturePinchUpdateEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_pinch_update(&self.0, &wire, data, event);
    }
    fn gesture_pinch_end(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &SeatGesturePinchEndEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_pinch_end(&self.0, &wire, data, event);
    }
    fn gesture_hold_begin(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &GestureHoldBeginEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_hold_begin(&self.0, &wire, data, event);
    }
    fn gesture_hold_end(
        &self,
        _: &Seat<WaylandState>,
        data: &mut WaylandState,
        event: &GestureHoldEndEvent,
    ) {
        let wire = data.seat.clone();
        PointerTarget::gesture_hold_end(&self.0, &wire, data, event);
    }
}

/// Export via XKB for canonical symbols, using per-key overrides to avoid SCTK 0.19's
/// disabled-repeat early return.
fn without_key_repeat(map: &str) -> Result<String> {
    use std::fmt::Write as _;
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        map.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .context("The keyboard layout could not be prepared.")?;
    let exported = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let mut overrides = String::new();
    for raw in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
        if let Some(name) = keymap.key_get_name(raw.into()) {
            let _ = writeln!(overrides, "key <{name}> {{ repeat=no }};");
        }
    }
    append_keymap_section(&exported, "xkb_symbols", &overrides)
}

pub(super) fn append_keymap_section(
    map: &str,
    section_name: &str,
    additions: &str,
) -> Result<String> {
    let mut exported = map.to_owned();
    let section = exported
        .find(section_name)
        .context("The keyboard layout has no symbols.")?;
    let start = section
        + exported[section..]
            .find('{')
            .context("The keyboard symbols are incomplete.")?;
    let mut depth = 0;
    let mut quoted = false;
    let mut escaped = false;
    let mut end = None;
    for (offset, character) in exported[start..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && character == '\\' {
            escaped = true;
            continue;
        }
        if character == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    exported.insert_str(
        end.context("The keyboard symbols are incomplete.")?,
        additions,
    );
    Ok(exported)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabling_repeat_preserves_layout_and_every_key_symbol() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "de",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let map = without_key_repeat(&original.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).unwrap();
        let result = xkb::Keymap::new_from_string(
            &context,
            map,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        for raw in original.min_keycode().raw()..=original.max_keycode().raw() {
            let code = raw.into();
            assert!(!result.key_repeats(code));
            for layout in 0..original.num_layouts_for_key(code) {
                for level in 0..original.num_levels_for_key(code, layout) {
                    assert_eq!(
                        original.key_get_syms_by_level(code, layout, level),
                        result.key_get_syms_by_level(code, layout, level)
                    );
                }
            }
        }
    }
}
