//! Pauses ambient bed and keystrokes while locked, sleeping, or display-off (sound host handles
//! other apps). Keystroke audio only fires on broker-delivered window keys without
//! Ctrl/Alt/Super—never desktop/lock/password prompts—and only the key kind leaves, never the
//! character.

use super::*;
use seeddesk_core::desktop_protocol::{DisplayPower, KeyInputSource};
use seeddesk_ui::appearance::theme::sounds::Keystroke;

pub(super) fn paused(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.locked()
        || state.power.lock_required
        || state.power.preparing
        || state.power.display_power != DisplayPower::On
}

pub(super) fn settle_theme_audio(state: &DesktopState) {
    crate::theme_audio::want(crate::theme_audio::Wanted {
        theme: seeddesk_ui::appearance::theme::current(),
        bed: seeddesk_ui::appearance::ambient_sounds(),
        typing: seeddesk_ui::appearance::typing_sounds(),
        paused: paused(state),
    });
}

pub(super) fn typing_keystroke(key: &KeyPress, source: &KeyInputSource) -> Option<Keystroke> {
    if key.state != ShortcutKeyState::Pressed
        || key.broker_owned
        || key.remote
        || !matches!(source, KeyInputSource::Physical)
        || key.modifiers.ctrl
        || key.modifiers.alt
        || key.modifiers.logo
    {
        return None;
    }
    Some(match key.evdev_code {
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => Keystroke::Enter,
        BACKSPACE_EVDEV_CODE | DELETE_EVDEV_CODE => Keystroke::Backspace,
        SPACE_EVDEV_CODE => Keystroke::Space,
        _ if key.text.is_some() => Keystroke::Ordinary,
        _ => return None,
    })
}

pub(super) fn sound_keystroke(
    state: &DesktopState,
    key: &KeyPress,
    source: &KeyInputSource,
    consumed: bool,
) {
    // The stream must know this request's wishes before it weighs the key:
    // the first key after Typing sounds is switched on is judged by them,
    // not by whatever the previous request left behind.
    settle_theme_audio(state);
    if consumed || !seeddesk_ui::appearance::typing_sounds() {
        return;
    }
    let Some(kind) = typing_keystroke(key, source) else {
        return;
    };
    if paused(state) || generation_state(state).authentication.is_some() {
        return;
    }
    crate::theme_audio::keystroke(kind);
}

/// Physical contacts are short, optional event sounds. They do not start a
/// stream of their own, and today's playback settings apply to each strike.
pub(super) fn sound_mechanism(
    state: &DesktopState,
    model: &seeddesk_ui::appearance::theme::reactions::mechanism::Mechanism,
    strike: seeddesk_ui::appearance::theme::reactions::mechanism::Strike,
) {
    if paused(state) || model.gain == 0.0 || !seeddesk_ui::appearance::event_sounds() {
        return;
    }
    crate::sound::play_theme(strike.name(), model.sound(strike), Default::default());
}
