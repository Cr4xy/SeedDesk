//! Project physical holds through the accepted keymap without borrowing any
//! synthetic, sticky, latched or locked input state.
use crate::desktop_protocol::ShortcutModifiers;
use smithay::input::keyboard::{xkb, Keycode};
use std::collections::BTreeSet;

/// `physical_keys` contains XKB keycodes from physical devices only. It may
/// contain duplicate holds from overlapping keyboards; each key contributes
/// once. The caller retains ownership of every source and its transitions.
pub(super) fn project_physical_modifiers(
    keymap: &xkb::Keymap,
    physical_keys: impl IntoIterator<Item = Keycode>,
) -> ShortcutModifiers {
    let keys = physical_keys.into_iter().collect::<BTreeSet<_>>();
    if keys.is_empty() {
        return ShortcutModifiers::default();
    }
    let mut physical = xkb::State::new(keymap);
    for key in keys {
        physical.update_key(key, xkb::KeyDirection::Down);
    }
    ShortcutModifiers {
        ctrl: physical.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_DEPRESSED),
        alt: physical.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_DEPRESSED),
        shift: physical.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_DEPRESSED),
        logo: physical.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_DEPRESSED),
    }
}

#[cfg(test)]
#[path = "physical_modifiers_tests.rs"]
mod tests;
