//! Characters the generation chose for the program window holding the
//! keyboard, such as an emoji picked from the character picker.
//!
//! A field that speaks `zwp_text_input_v3` receives the text as one commit,
//! exactly as an input method's composed text arrives. Anything else — a
//! program without that protocol, or an X11 program while no input method is
//! chosen — receives keys: the focused client alone is sent the person's own
//! keymap extended with these characters' symbols, the keys carrying them are
//! pressed and released, and the seat's real modifiers are sent back. The
//! extended map stays with that client, because an X11 client reads a changed
//! map asynchronously and must still decode those keys when it does. Its
//! ordinary layouts come first and unchanged, so ordinary keys keep their
//! meaning; the next ordinary keymap change replaces it.
use super::*;
use input_text::TextMap;
use smithay::wayland::text_input::TextInputSeat;

impl Runtime {
    pub(super) fn insert_text(&mut self, text: &str) -> Result<()> {
        let text_input = self.wayland.seat.text_input().clone();
        if text_input.commit_text(text) {
            return Ok(());
        }
        let focus = self
            .wayland
            .keyboard
            .current_focus()
            .context("No window has the keyboard.")?;
        let surface = focus.surface().clone();
        let client = surface
            .client()
            .context("The window being typed into has closed.")?;
        ensure!(
            self.wayland.client_has_keyboard(&surface),
            "The window being typed into does not accept typing."
        );
        let keyboard = self.wayland.keyboard.clone();
        let ordinary = self.wayland.keyboard_map(&keyboard);
        let previous = self
            .input_routing
            .inserted_text
            .as_ref()
            .filter(|(owner, _)| *owner == client.id())
            .map(|(_, map)| map);
        // A client whose added symbols are all used starts a fresh set: the
        // keys that carried its earlier characters were long since decoded.
        let map = TextMap::prepare(previous, &ordinary, text)
            .or_else(|_| TextMap::prepare(None, &ordinary, text))?;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            map.wire.clone(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .context("The keyboard layout could not be prepared.")?;
        let shift = 1u32.checked_shl(keymap.mod_get_index("Shift")).unwrap_or(0);
        let mut state = xkb::State::new(&keymap);
        self.wayland.deliver_keyboard_map(&client, &map.wire)?;
        for character in text.chars() {
            let stroke = map.stroke(character);
            state.update_mask(
                if stroke.shift { shift } else { 0 },
                0,
                0,
                0,
                0,
                stroke.group,
            );
            let mut modifiers = ModifiersState::default();
            modifiers.serialized.depressed = state.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            modifiers.serialized.layout_effective =
                state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
            self.wayland.deliver_keyboard_modifiers(
                &surface,
                modifiers,
                SERIAL_COUNTER.next_serial(),
            );
            for key_state in [KeyState::Pressed, KeyState::Released] {
                self.wayland.deliver_keyboard_key(
                    &surface,
                    Keycode::new(stroke.code),
                    key_state,
                    SERIAL_COUNTER.next_serial(),
                    seat_time(),
                );
            }
        }
        self.wayland.deliver_keyboard_modifiers(
            &surface,
            keyboard.modifier_state(),
            SERIAL_COUNTER.next_serial(),
        );
        self.input_routing.inserted_text = Some((client.id(), map));
        Ok(())
    }
}

/// The seat's own clock, as libinput stamps physical keys.
fn seat_time() -> u32 {
    smithay::utils::Time::<smithay::utils::Monotonic>::from(crate::clock::behaviour_monotonic())
        .as_millis()
}
